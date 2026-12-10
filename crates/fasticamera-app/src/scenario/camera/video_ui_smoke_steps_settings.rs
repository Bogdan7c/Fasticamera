//! Шаги сценария `video`, работающие со входом в режим, поповером формата и страницами `Settings → Video ›`.
//!
//! Страницы настроек проходит [`SettingsDriver`]: он «нажимает» только те строки, которые открытая страница
//! реально предлагает (см. `video_ui_smoke_view`), и после каждого нажатия ждёт ПОДТВЕРЖДЕНИЯ в наблюдаемом
//! состоянии (открылась нужная страница, живая настройка изменилась). Подсунуть изменение мимо страницы нельзя.

use std::time::{Duration, Instant};

use camera_screen::modes::CaptureMode;
use camera_screen::settings_page::{RowIntent, ToggleTarget};
use camera_screen::tools::{ToolId, ToolOption};
use camera_screen::{CameraPresence, ScreenAction, SettingsPage};
use render_loop::viewfinder::VideoViewAssistMode;
use settings_contract::{SettingChange, SettingItem, VideoQuickChoice, VideoSettings};
use video_contract::{
    AudioFormat, AudioFormatKind, PcmBitDepth, StabilizationMode, VideoColorMode, VideoColorProfile, VideoFps,
    VideoResolution, ViewAssistMode,
};

use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::{Cmds, Poll, SmokeStep, armed_spec_verdict, need_probe, need_ui};
use crate::camera_screen_source::{ModeKind, PanelKind};

/// Минимальная пауза между повторными «назад» в [`SettingsDriver`] (страница успевает смениться).
/// Выбор строки страницы настроек: функция без захвата (так её держит `RowWant::Choose`).
type ChangeMatcher = fn(&SettingChange) -> bool;
/// Подтверждение значения по живым настройкам видео: функция без захвата (так её держит `Goal::Live`).
type VideoMatcher = fn(&VideoSettings) -> bool;

const BACK_REPEAT_GAP: Duration = Duration::from_millis(350);

/// Какую строку открытой страницы нажать.
#[derive(Clone, Copy)]
pub enum RowWant {
    /// Строка-подстраница.
    Open(SettingsPage),
    /// Вариант выбора: изменение настройки, которое он отправит.
    Choose(fn(&SettingChange) -> bool),
    /// Переключатель.
    Toggle(ToggleTarget),
}

impl RowWant {
    fn matches(self, intent: &RowIntent) -> bool {
        match (self, intent) {
            (Self::Open(wanted), RowIntent::Open(page)) => wanted == *page,
            (Self::Choose(wanted), RowIntent::Choose(change)) => wanted(change),
            (Self::Toggle(wanted), RowIntent::Toggle(target)) => wanted == *target,
            _ => false,
        }
    }
}

/// Чем подтверждается нажатие.
#[derive(Clone, Copy)]
pub enum Goal {
    /// Открылась страница.
    Page(SettingsPage),
    /// Живые настройки видео приняли значение.
    Live(fn(&VideoSettings) -> bool),
}

#[derive(Clone, Copy)]
enum Op {
    /// Открыть меню Controls.
    OpenMenu,
    /// Выбрать в меню `Settings`; подтверждение — главная страница.
    OpenSettings,
    /// Нажать строку и дождаться подтверждения.
    Tap(RowWant, Goal),
    /// Назад на страницу `Page`.
    BackTo(SettingsPage),
    /// Выйти из настроек в камеру: страница закрыта, камера живая.
    CloseAll,
    /// Открыть карточку `STAB` из меню Controls; подтверждение — открыто подменю инструмента.
    OpenStabilizationCard,
    /// Нажать режим на карточке `STAB`: ровно то действие, которым карточка меняет ЖИВОЕ значение (умолчание
    /// страницы не трогается); подтверждение — живые настройки приняли режим. Прямой `SettingChangeRequested` при
    /// закрытой странице настроек экран отвергает (`Rejection::SettingsPageClosed`), поэтому так нельзя.
    ChooseStabilizationOnCard(StabilizationMode),
    /// Закрыть меню Controls (карточка закрывается вместе с ним); подтверждение — панели закрыты.
    CloseMenu,
}

/// Исполнитель сценария по страницам настроек.
pub struct SettingsDriver {
    ops: Vec<Op>,
    cursor: usize,
    issued_at: Option<Instant>,
}

impl SettingsDriver {
    fn new(ops: Vec<Op>) -> Self {
        Self {
            ops,
            cursor: 0,
            issued_at: None,
        }
    }

    /// Проход по `Settings → Video ›` с настройкой `LOG + View Assist + WAV 24-bit + стабилизация Standard`:
    /// формат, цвет, звук, стабилизация и страница места сохранения.
    pub fn log_wav_pass() -> Self {
        Self::new(vec![
            Op::OpenMenu,
            Op::OpenSettings,
            Op::Tap(RowWant::Open(SettingsPage::Video), Goal::Page(SettingsPage::Video)),
            Op::Tap(
                RowWant::Open(SettingsPage::Choice(SettingItem::VideoColorProfile)),
                Goal::Page(SettingsPage::Choice(SettingItem::VideoColorProfile)),
            ),
            Op::Tap(
                RowWant::Choose(|change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::ColorMode(VideoColorMode::Log))
                    )
                }),
                Goal::Live(|video| video.color == VideoColorProfile::LogAcescct),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::Tap(
                RowWant::Toggle(ToggleTarget::VideoViewAssist),
                Goal::Live(|video| video.view_assist == ViewAssistMode::Rec709Preview),
            ),
            Op::Tap(
                RowWant::Open(SettingsPage::Choice(SettingItem::VideoAudioFormat)),
                Goal::Page(SettingsPage::Choice(SettingItem::VideoAudioFormat)),
            ),
            Op::Tap(
                RowWant::Choose(|change| {
                    matches!(change, SettingChange::VideoAudioFormatKind(AudioFormatKind::WavLpcm))
                }),
                Goal::Live(|video| matches!(video.audio.format, AudioFormat::WavLpcm { .. })),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::Tap(
                RowWant::Open(SettingsPage::VideoAudioQuality),
                Goal::Page(SettingsPage::VideoAudioQuality),
            ),
            Op::Tap(
                RowWant::Choose(|change| matches!(change, SettingChange::VideoWavBitDepth(PcmBitDepth::Bits24))),
                Goal::Live(|video| {
                    video.audio.format
                        == AudioFormat::WavLpcm {
                            bits: PcmBitDepth::Bits24,
                        }
                }),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::Tap(
                RowWant::Open(SettingsPage::Choice(SettingItem::VideoStabilizationMode)),
                Goal::Page(SettingsPage::Choice(SettingItem::VideoStabilizationMode)),
            ),
            Op::Tap(
                RowWant::Choose(|change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(StabilizationMode::Standard))
                    )
                }),
                Goal::Live(|video| video.stabilization.mode == StabilizationMode::Standard),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::Tap(
                RowWant::Open(SettingsPage::VideoStorageDestination),
                Goal::Page(SettingsPage::VideoStorageDestination),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::CloseAll,
        ])
    }

    /// Возврат к `SDR + AAC` (перед записью фронталкой): цвет и звук через те же страницы.
    pub fn sdr_aac_restore() -> Self {
        Self::new(vec![
            Op::OpenMenu,
            Op::OpenSettings,
            Op::Tap(RowWant::Open(SettingsPage::Video), Goal::Page(SettingsPage::Video)),
            Op::Tap(
                RowWant::Open(SettingsPage::Choice(SettingItem::VideoColorProfile)),
                Goal::Page(SettingsPage::Choice(SettingItem::VideoColorProfile)),
            ),
            Op::Tap(
                RowWant::Choose(|change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::ColorMode(VideoColorMode::Sdr))
                    )
                }),
                Goal::Live(|video| video.color == VideoColorProfile::Sdr8Rec709),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::Tap(
                RowWant::Open(SettingsPage::Choice(SettingItem::VideoAudioFormat)),
                Goal::Page(SettingsPage::Choice(SettingItem::VideoAudioFormat)),
            ),
            Op::Tap(
                RowWant::Choose(|change| matches!(change, SettingChange::VideoAudioFormatKind(AudioFormatKind::Aac))),
                Goal::Live(|video| matches!(video.audio.format, AudioFormat::Aac { .. })),
            ),
            Op::BackTo(SettingsPage::Video),
            Op::CloseAll,
        ])
    }

    /// Выбор стабилизации `mode` на странице `Settings → Video › Stabilization`. Те же строки страниц, что нажимает
    /// владелец: подсунуть значение мимо страницы нельзя.
    pub fn stabilization(mode: StabilizationMode) -> Self {
        // `Horizon` в 4K доступен только до 30 к/с (решение владельца 10.12.2026), и доступность считается по формату
        // той группы, которую меняют: страница `Settings → Video` правит УМОЛЧАНИЯ (у них формат по умолчанию, 4K60 —
        // строки `Horizon` там нет), а запись идёт по ЖИВОМУ формату, который сценарий уже выставил поповером формата.
        // Поэтому `Horizon` выбирается карточкой стабилизации экрана VIDEO (меню → STAB → режим → закрыть меню),
        // то есть теми же действиями и тем же живым значением, что у человека.
        if mode == StabilizationMode::Horizon {
            return Self::new(vec![
                Op::OpenMenu,
                Op::OpenStabilizationCard,
                Op::ChooseStabilizationOnCard(mode),
                Op::CloseMenu,
            ]);
        }
        // Выбор и подтверждение — функции без захвата (`fn`), поэтому по режиму они выбираются явно.
        let (choose, accepted): (ChangeMatcher, VideoMatcher) = match mode {
            StabilizationMode::Off => (
                |change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(StabilizationMode::Off))
                    )
                },
                |video| video.stabilization.mode == StabilizationMode::Off,
            ),
            StabilizationMode::Standard => (
                |change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(StabilizationMode::Standard))
                    )
                },
                |video| video.stabilization.mode == StabilizationMode::Standard,
            ),
            StabilizationMode::Action => (
                |change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(StabilizationMode::Action))
                    )
                },
                |video| video.stabilization.mode == StabilizationMode::Action,
            ),
            StabilizationMode::Horizon => (
                |change| {
                    matches!(
                        change,
                        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))
                    )
                },
                |video| video.stabilization.mode == StabilizationMode::Horizon,
            ),
        };
        Self::new(vec![
            Op::OpenMenu,
            Op::OpenSettings,
            Op::Tap(RowWant::Open(SettingsPage::Video), Goal::Page(SettingsPage::Video)),
            Op::Tap(
                RowWant::Open(SettingsPage::Choice(SettingItem::VideoStabilizationMode)),
                Goal::Page(SettingsPage::Choice(SettingItem::VideoStabilizationMode)),
            ),
            Op::Tap(RowWant::Choose(choose), Goal::Live(accepted)),
            Op::BackTo(SettingsPage::Video),
            Op::CloseAll,
        ])
    }

    /// Номер текущей операции (для причины таймаута).
    pub fn position(&self) -> String {
        format!("{}/{}", self.cursor, self.ops.len())
    }

    /// Один опрос. `Ok(true)` — все операции выполнены и подтверждены.
    pub fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Result<bool, String> {
        let Some(op) = self.ops.get(self.cursor).copied() else {
            return Ok(true);
        };
        let ui = need_ui(obs)?;
        let page = ui.page.as_ref().map(|view| view.page);
        let confirmed = match op {
            Op::OpenMenu => obs.screen.state.panel == PanelKind::ControlsMenu,
            Op::OpenSettings => obs.screen.state.settings_open && page == Some(SettingsPage::Main),
            Op::Tap(_, Goal::Page(wanted)) => page == Some(wanted),
            Op::Tap(_, Goal::Live(accepted)) => accepted(&ui.live),
            Op::OpenStabilizationCard => obs.screen.state.panel == PanelKind::Submenu,
            Op::ChooseStabilizationOnCard(mode) => ui.live.stabilization.mode == mode,
            Op::CloseMenu => obs.screen.state.panel == PanelKind::Closed,
            Op::BackTo(wanted) => page == Some(wanted),
            Op::CloseAll => {
                !obs.screen.state.settings_open && obs.screen.presence == CameraPresence::Live && obs.shows_live
            }
        };
        if self.issued_at.is_some() && confirmed {
            self.cursor += 1;
            self.issued_at = None;
            return Ok(self.cursor >= self.ops.len());
        }
        let may_issue = match self.issued_at {
            None => true,
            // Назад повторяем, пока страница не закрыта (каждое «назад» уходит на ступень выше).
            Some(at) => matches!(op, Op::CloseAll) && obs.now.saturating_duration_since(at) >= BACK_REPEAT_GAP,
        };
        if !may_issue {
            return Ok(false);
        }
        match op {
            Op::OpenMenu => cmds.actions.push(ScreenAction::ControlsMenuOpenRequested),
            Op::OpenSettings => cmds.actions.push(ScreenAction::ControlsItemSelected(ToolId::Settings)),
            Op::Tap(want, _) => {
                let offer = ui
                    .page
                    .as_ref()
                    .and_then(|view| view.find_row(|intent| want.matches(intent)))
                    .ok_or_else(|| {
                        format!(
                            "страница {page:?} не предлагает нужной строки (операция {})",
                            self.position()
                        )
                    })?;
                let action = offer
                    .tap_action()
                    .ok_or_else(|| format!("строка страницы {page:?} не нажимается: {:?}", offer.intent))?;
                cmds.actions.push(action);
            }
            Op::OpenStabilizationCard => cmds
                .actions
                .push(ScreenAction::ControlsItemSelected(ToolId::Stabilization)),
            Op::ChooseStabilizationOnCard(mode) => cmds
                .actions
                .push(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(mode))),
            Op::CloseMenu => cmds.actions.push(ScreenAction::ControlsMenuCloseRequested),
            Op::BackTo(_) | Op::CloseAll => cmds.actions.push(ScreenAction::SettingsBackRequested),
        }
        self.issued_at = Some(obs.now);
        Ok(false)
    }
}

/// Шаг 1: вход в режим `VIDEO`; превью уже взведено под формат записи (превью = запись).
pub struct EnterVideoMode {
    entered: bool,
    /// Почему путь ещё не признан взведённым (последний отказ сверки): попадает в причину таймаута,
    /// чтобы на телефоне было видно, какое именно условие не сошлось, а не только «ждали».
    last_mismatch: Option<String>,
}

impl EnterVideoMode {
    pub fn new() -> Self {
        Self {
            entered: false,
            last_mismatch: None,
        }
    }
}

impl SmokeStep for EnterVideoMode {
    fn name(&self) -> &'static str {
        "enter_video_mode"
    }

    fn stage(&self) -> String {
        match (self.entered, &self.last_mismatch) {
            (false, _) => "вход в режим".to_owned(),
            (true, None) => "ждём взведённый путь".to_owned(),
            (true, Some(mismatch)) => format!("ждём взведённый путь: {mismatch}"),
        }
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        if !self.entered {
            cmds.actions.push(ScreenAction::ModeSelected(CaptureMode::Video));
            self.entered = true;
            return Poll::Wait;
        }
        if obs.screen.state.mode != ModeKind::Video {
            self.last_mismatch = Some(format!("экран в режиме {:?}", obs.screen.state.mode));
            return Poll::Wait;
        }
        if !obs.shows_live {
            self.last_mismatch = Some("видоискатель не показывает живую картинку".to_owned());
            return Poll::Wait;
        }
        let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
            (Ok(ui), Ok(probe)) => (ui, probe),
            (Err(reason), _) | (_, Err(reason)) => return Poll::Fail(reason),
        };
        match armed_spec_verdict(probe, ui, obs.stream_fps) {
            Ok(()) => Poll::Done(format!(
                "VIDEO, превью взведено: {} (путь {:?}, камера {:?} к/с)",
                ui.pill.format_label, probe.extent, obs.stream_fps
            )),
            Err(mismatch) => {
                self.last_mismatch = Some(mismatch);
                Poll::Wait
            }
        }
    }
}

/// Формат, который шаг поповера выбирает и проверяет: разрешение, частота, цвет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatTarget {
    pub resolution: VideoResolution,
    pub fps: VideoFps,
    pub color: VideoColorProfile,
}

impl FormatTarget {
    /// Формат сценария `video`: `4K · 60 · SDR`.
    pub const UHD_4K_60_SDR: Self = Self {
        resolution: VideoResolution::Uhd4K,
        fps: VideoFps::Fps60,
        color: VideoColorProfile::Sdr8Rec709,
    };

    /// Живые настройки видео уже на этом формате.
    fn matches_live(self, live: &VideoSettings) -> bool {
        live.resolution == self.resolution && live.fps == self.fps && live.color == self.color
    }
}

/// Сколько поповер может быть закрыт при несошедшихся настройках, прежде чем это станет провалом с причиной:
/// выбор формата доходит до живых настроек за несколько тиков, а не за секунды.
const FORMAT_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Шаг 2: поповер формата — выбрать формат и убедиться, что экран, настройки и взведённый путь согласны.
pub struct FormatPopover {
    name: &'static str,
    target: FormatTarget,
    stage: PopoverStage,
    /// С какого момента поповер закрыт, а формат ещё не сошёлся.
    closed_since: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PopoverStage {
    Open,
    WaitOpened,
    WaitClosedAndArmed,
}

impl FormatPopover {
    /// Шаг сценария `video`: `4K · 60 · SDR`.
    pub fn new() -> Self {
        Self::for_target("format_popover_4k60", FormatTarget::UHD_4K_60_SDR)
    }

    /// Шаг под произвольный формат; `name` — имя шага в отчёте.
    pub fn for_target(name: &'static str, target: FormatTarget) -> Self {
        Self {
            name,
            target,
            stage: PopoverStage::Open,
            closed_since: None,
        }
    }
}

impl SmokeStep for FormatPopover {
    fn name(&self) -> &'static str {
        self.name
    }

    fn stage(&self) -> String {
        format!("{:?}", self.stage)
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.stage {
            PopoverStage::Open => {
                cmds.actions.push(ScreenAction::VideoFormatPillTapped);
                self.stage = PopoverStage::WaitOpened;
                Poll::Wait
            }
            PopoverStage::WaitOpened => {
                if obs.screen.state.panel == PanelKind::VideoFormatPopover {
                    cmds.actions
                        .push(ScreenAction::VideoResolutionSelected(self.target.resolution));
                    cmds.actions.push(ScreenAction::VideoFpsSelected(self.target.fps));
                    cmds.actions
                        .push(ScreenAction::VideoColorProfileSelected(self.target.color));
                    cmds.actions.push(ScreenAction::VideoFormatPillTapped);
                    self.stage = PopoverStage::WaitClosedAndArmed;
                }
                Poll::Wait
            }
            PopoverStage::WaitClosedAndArmed => {
                if obs.screen.state.panel != PanelKind::Closed {
                    return Poll::Wait;
                }
                let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
                    (Ok(ui), Ok(probe)) => (ui, probe),
                    (Err(reason), _) | (_, Err(reason)) => return Poll::Fail(reason),
                };
                let live_is_target = self.target.matches_live(&ui.live);
                let pill_is_target =
                    ui.pill.effective_resolution == self.target.resolution && ui.pill.effective_fps == self.target.fps;
                if !(live_is_target && pill_is_target) {
                    // Выбор мог не пройти (формат недоступен камере): через FORMAT_SETTLE_TIMEOUT это провал
                    // с видимой причиной, а не молчаливое ожидание общего таймаута стадии.
                    let since = *self.closed_since.get_or_insert(obs.now);
                    if obs.now.saturating_duration_since(since) > FORMAT_SETTLE_TIMEOUT {
                        return Poll::Fail(format!(
                            "формат {:?} не принят: живые настройки {:?}/{:?}/{:?}, плашка «{}» ({:?}/{:?})",
                            self.target,
                            ui.live.resolution,
                            ui.live.fps,
                            ui.live.color,
                            ui.pill.format_label,
                            ui.pill.effective_resolution,
                            ui.pill.effective_fps
                        ));
                    }
                    return Poll::Wait;
                }
                match armed_spec_verdict(probe, ui, obs.stream_fps) {
                    Ok(()) => Poll::Done(format!(
                        "плашка «{}», живые настройки {:?}/{:?}/{:?}, путь взведён {:?}, камера {:?} к/с",
                        ui.pill.format_label,
                        self.target.resolution,
                        self.target.fps,
                        self.target.color,
                        probe.extent,
                        obs.stream_fps
                    )),
                    Err(_) => Poll::Wait,
                }
            }
        }
    }
}

/// Шаг 4: проход по `Settings → Video ›` строками страниц и настройка `LOG + View Assist + WAV 24 + Stab`.
pub struct SettingsVideoPass {
    driver: SettingsDriver,
}

impl SettingsVideoPass {
    pub fn new() -> Self {
        Self {
            driver: SettingsDriver::log_wav_pass(),
        }
    }
}

impl SmokeStep for SettingsVideoPass {
    fn name(&self) -> &'static str {
        "settings_video_log_wav"
    }

    fn stage(&self) -> String {
        format!("операция {}", self.driver.position())
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.driver.poll(obs, cmds) {
            Err(reason) => return Poll::Fail(reason),
            Ok(false) => return Poll::Wait,
            Ok(true) => {}
        }
        // Настройки приняты; камера обязана перевзвести путь под LOG и показать View Assist.
        let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
            (Ok(ui), Ok(probe)) => (ui, probe),
            (Err(reason), _) | (_, Err(reason)) => return Poll::Fail(reason),
        };
        if armed_spec_verdict(probe, ui, obs.stream_fps).is_err()
            || probe.view_assist != VideoViewAssistMode::Rec709Preview
        {
            return Poll::Wait;
        }
        if !ui.pill.view_assist_active || ui.pill.color_tag != Some("LOG") {
            return Poll::Fail(format!(
                "плашка не показывает LOG + View Assist: tag={:?}, view_assist={}",
                ui.pill.color_tag, ui.pill.view_assist_active
            ));
        }
        Poll::Done(format!(
            "страницы Video/цвет/звук/стабилизация/хранение пройдены строками; LOG + View Assist: путь {:?} {:?}, \
             WAV 24-bit, стабилизация {:?}",
            probe.color_mode, probe.extent, ui.live.stabilization.mode
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_want_matches_only_its_own_intent_kind() {
        let open_video = RowWant::Open(SettingsPage::Video);
        assert!(open_video.matches(&RowIntent::Open(SettingsPage::Video)));
        assert!(!open_video.matches(&RowIntent::Open(SettingsPage::Denoise)));
        assert!(!open_video.matches(&RowIntent::Inert));
        let toggle = RowWant::Toggle(ToggleTarget::VideoViewAssist);
        assert!(toggle.matches(&RowIntent::Toggle(ToggleTarget::VideoViewAssist)));
        assert!(!toggle.matches(&RowIntent::Toggle(ToggleTarget::VideoLockCamera)));
        let log = RowWant::Choose(|change| {
            matches!(
                change,
                SettingChange::VideoDefault(VideoQuickChoice::ColorMode(VideoColorMode::Log))
            )
        });
        assert!(log.matches(&RowIntent::Choose(SettingChange::VideoDefault(
            VideoQuickChoice::ColorMode(VideoColorMode::Log)
        ))));
        assert!(!log.matches(&RowIntent::Choose(SettingChange::VideoDefault(
            VideoQuickChoice::ColorMode(VideoColorMode::Sdr)
        ))));
    }
}
