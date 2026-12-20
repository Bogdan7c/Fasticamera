//! Настройки приложения глазами экрана (решения 346–357): один владелец — приложение (`app-config`), экран только
//! **читает** последний снимок и шлёт намерения `Effect::Settings`.
//!
//! # Инварианты
//! * Экран настройки не хранит: значения страницы, сетка, уровень, шаг EV, слоты таймера, сторона кнопки белого и
//!   формат снимка берутся из [`SettingsView::snapshot`]. Свою копию значения экран не заводит.
//! * До первого снимка работают **умолчания из `ScreenConfig`** (`exposure`, `timer`, `white.button_side`,
//!   `capture.primary_format`): приложение присылает снимок при старте, но экран обязан жить и без него (тесты,
//!   сценарии, запуск без `app-config`). После снимка правда одна — снимок; конфиг экрана остаётся лишь запасом.
//! * Маршрут страницы ([`SettingsRoute`]) — состояние экрана (куда пользователь дошёл), а не настройка.
//! * Уведомления страницы (итог выбора папки/USB, итог ввода числа) — тоже состояние экрана, хранятся типом
//!   (`SafNotice`, `NumericNotice`), текст строит страница. Уход со страницы (вперёд, назад, закрытие) их гасит;
//!   уведомление пикера гасит и смена места записи.

mod clear_confirmation;
mod debug_badge_fact;
mod fallback;
pub(crate) mod memory;
mod route;
mod scene_sharing;
pub(crate) mod storage_watch;
mod wish;

use std::sync::Arc;

use settings_contract::{Aid, FramingAids, PausePreviewSwitch, SettingsSnapshot};
use shell_contract::saf_storage::SafPickRequestId;
use shell_contract::text_input::TextRequestId;

pub use clear_confirmation::{ClearConfirmation, ClearTarget};
pub use debug_badge_fact::DebugBadgeVisibility;
pub use fallback::FallbackValues;
pub use route::{BackOutcome, SettingsPage, SettingsRoute};
pub(crate) use scene_sharing::StatusVerdict;
pub use scene_sharing::{SceneSharing, SceneSharingStatus, SceneSharingSwitch, SceneSharingView};
pub use wish::CameraActivityWish;

use crate::config::ScreenConfig;
use crate::exposure::ExposureConfig;
use crate::settings_page::{NumericNotice, SafNotice, SafPickerTarget, SliderTarget};
use crate::shutter::PrimaryFormat;
use crate::shutter::TimerConfig;
use crate::white_config::WhiteButtonSide;

/// Состояние асинхронного ввода числа с клавиатуры в настройках.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumericInputFlow {
    Idle,
    /// Запрос отправлен, ждём `TextRequestIssued { id }`.
    AwaitingId(SliderTarget),
    /// Диалог открыт и ждёт `TextInputFinished(result)` с номером `id`.
    Pending {
        id: TextRequestId,
        target: SliderTarget,
    },
}

/// Состояние асинхронного выбора папки / USB OTG через системный Android SAF-пикер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SafPickFlow {
    Idle,
    AwaitingId(SafPickerTarget),
    Pending {
        id: SafPickRequestId,
        target: SafPickerTarget,
    },
}

/// Что экран знает о настройках приложения.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsView {
    snapshot: Option<Arc<SettingsSnapshot>>,
    /// Сколько снимков принято за жизнь экрана: «пришёл ли новый снимок» не зависит от того, как владелец
    /// нумерует поколения.
    accepted_snapshots: u64,
    fallback: FallbackValues,
    route: SettingsRoute,
    /// Сколько раз владелец отверг изменение (диагностика; значение на экране при отказе не меняется).
    rejected_changes: u32,
    /// Итог последнего выбора папки/USB OTG (тип, текст — в таблице текстов страницы).
    saf_notice: Option<SafNotice>,
    /// Итог последнего ввода числа с клавиатуры (прижато к границе / не число).
    numeric_notice: Option<NumericNotice>,
    numeric_input: NumericInputFlow,
    saf_pick: SafPickFlow,
    /// Подтверждение очистки журналов или сцен на странице `Debug` (двойное касание строки).
    clear_confirmation: ClearConfirmation,
    /// Какой SAF-каталог перестал быть местом записи (его постоянное право пора отпустить).
    storage_watch: storage_watch::StorageWatch,
    /// Показан ли значок «Debug»: факт приложения о ДЕЙСТВУЮЩИХ тумблерах (закреп запуска поверх выбора), а не
    /// вывод из снимка.
    debug_badge: DebugBadgeVisibility,
    /// Раздача RAW-сцен по сети: положение тумблера «Share Scenes» и факт приложения. Состояние экрана, живёт до
    /// закрытия приложения, в настройки не пишется.
    scene_sharing: SceneSharing,
    /// Тумблер «Pause Preview», как он ДЕЙСТВУЕТ (факт приложения: закреп запуска поверх выбора человека, в снимке
    /// его нет). Пока приложение ничего не сообщило — «выключено»: паузу без его слова не ставим.
    preview_pause: PausePreviewSwitch,
}

impl SettingsView {
    pub(crate) fn new(config: &ScreenConfig) -> Self {
        Self {
            snapshot: None,
            accepted_snapshots: 0,
            fallback: FallbackValues::of(config),
            route: SettingsRoute::default(),
            rejected_changes: 0,
            saf_notice: None,
            numeric_notice: None,
            numeric_input: NumericInputFlow::Idle,
            saf_pick: SafPickFlow::Idle,
            clear_confirmation: ClearConfirmation::default(),
            storage_watch: storage_watch::StorageWatch::default(),
            debug_badge: DebugBadgeVisibility::default(),
            scene_sharing: SceneSharing::default(),
            preview_pause: PausePreviewSwitch::Off,
        }
    }

    /// Последний снимок; `None` — приложение его ещё не прислало.
    pub fn snapshot(&self) -> Option<&Arc<SettingsSnapshot>> {
        self.snapshot.as_ref()
    }

    pub(crate) fn accept_snapshot(&mut self, snapshot: Arc<SettingsSnapshot>) {
        self.storage_watch.observe(&snapshot.settings.video.storage);
        self.snapshot = Some(snapshot);
        self.accepted_snapshots = self.accepted_snapshots.saturating_add(1);
    }

    /// Каталог SAF, переставший быть местом записи на последнем снимке: его право пора отпустить (отдаётся один раз).
    pub(crate) fn take_unused_saf_tree(&mut self) -> Option<String> {
        self.storage_watch.take_unused_tree()
    }

    /// Экран предложил владельцу настроек каталог из пикера местом записи и ждёт вердикта.
    pub(crate) fn propose_saf_tree(&mut self, tree_uri: &str) {
        self.storage_watch.propose_tree(tree_uri);
    }

    /// Владелец отверг смену места записи: каталог, предложенный из пикера, чьё право надо отпустить (один раз).
    pub(crate) fn take_rejected_saf_proposal(&mut self) -> Option<String> {
        self.storage_watch.take_rejected_proposal()
    }

    /// Указывает ли действующее место записи именно на этот каталог SAF (до снимка — нет).
    pub(crate) fn storage_uses_tree(&self, tree_uri: &str) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| storage_watch::saf_tree_of(&snapshot.settings.video.storage))
            == Some(tree_uri)
    }

    /// Сколько снимков принято за жизнь экрана (растёт с каждым снимком, даже с тем же поколением).
    pub fn accepted_snapshots(&self) -> u64 {
        self.accepted_snapshots
    }

    pub(crate) fn note_rejection(&mut self) {
        self.rejected_changes = self.rejected_changes.saturating_add(1);
    }

    /// Сколько изменений владелец отверг за жизнь экрана.
    pub fn rejected_changes(&self) -> u32 {
        self.rejected_changes
    }

    /// Маршрут страницы настроек (пуст — страница закрыта).
    pub fn route(&self) -> &SettingsRoute {
        &self.route
    }

    /// Открывает главную страницу настроек. Уведомления прежнего посещения не переносятся.
    pub(crate) fn open_main_page(&mut self) {
        self.forget_page_notices();
        self.route.open_main();
    }

    /// Переход «вперёд» на подстраницу. Уведомления относятся к странице, где их показали, — уходя, гасим.
    pub(crate) fn push_page(&mut self, page: SettingsPage) {
        self.forget_page_notices();
        self.route.push(page);
    }

    /// «Назад» (или закрытие страницы с верхнего уровня): уведомления страницы, с которой ушли, гаснут.
    pub(crate) fn go_back(&mut self) -> BackOutcome {
        let outcome = self.route.back();
        if outcome != BackOutcome::NothingOpen {
            self.forget_page_notices();
        }
        outcome
    }

    /// Уведомление выбора места сохранения, если оно есть.
    pub fn saf_notice(&self) -> Option<SafNotice> {
        self.saf_notice
    }

    pub(crate) fn set_saf_notice(&mut self, notice: Option<SafNotice>) {
        self.saf_notice = notice;
    }

    /// Уведомление ввода числа с клавиатуры, если оно есть.
    pub fn numeric_notice(&self) -> Option<NumericNotice> {
        self.numeric_notice
    }

    pub(crate) fn set_numeric_notice(&mut self, notice: Option<NumericNotice>) {
        self.numeric_notice = notice;
    }

    /// Гасит уведомление ввода числа, если оно про ползунок `target` (новое значение этого ползунка его устаревает).
    pub(crate) fn forget_numeric_notice_of(&mut self, target: SliderTarget) {
        if self.numeric_notice.is_some_and(|notice| notice.target == target) {
            self.numeric_notice = None;
        }
    }

    fn forget_page_notices(&mut self) {
        self.saf_notice = None;
        self.numeric_notice = None;
        // Ушли со страницы (вперёд, назад, закрыли): взведённая очистка не должна дожидаться возвращения.
        self.clear_confirmation.disarm();
    }

    /// Подтверждение очистки журналов или сцен (для страницы и редьюсера).
    pub fn clear_confirmation(&self) -> ClearConfirmation {
        self.clear_confirmation
    }

    /// Первое касание строки очистки `target`: она ждёт подтверждения `window_ms` после `now`; другая строка очистки
    /// при этом теряет взвод.
    pub(crate) fn arm_clear(
        &mut self,
        target: ClearTarget,
        now: shell_contract::clock::MonotonicNanos,
        window_ms: u32,
    ) {
        self.clear_confirmation.arm(target, now, window_ms);
    }

    /// Снимает ожидание подтверждения очистки (подтверждено или отменено другим действием).
    pub(crate) fn disarm_clear(&mut self) {
        self.clear_confirmation.disarm();
    }

    /// Время идёт: просроченное первое касание больше не ждёт подтверждения.
    pub(crate) fn expire_clear(&mut self, now: shell_contract::clock::MonotonicNanos) {
        self.clear_confirmation.expire_if_due(now);
    }

    pub(crate) fn numeric_input(&self) -> NumericInputFlow {
        self.numeric_input
    }

    pub(crate) fn set_numeric_input(&mut self, flow: NumericInputFlow) {
        self.numeric_input = flow;
    }

    pub(crate) fn saf_pick(&self) -> SafPickFlow {
        self.saf_pick
    }

    pub(crate) fn set_saf_pick(&mut self, flow: SafPickFlow) {
        self.saf_pick = flow;
    }

    /// Сетка и уровень из снимка (до снимка — выключены).
    pub fn framing_aids(&self) -> FramingAids {
        self.snapshot
            .as_ref()
            .map_or_else(FramingAids::default, |snapshot| snapshot.settings.aids)
    }

    /// Нужен ли значок «Debug» на экране камеры (пока приложение не сообщило — нет): действует журнал «чёрного
    /// ящика» ИЛИ запись RAW-сцены. Решение приложения (оно знает закрепы запуска), см. [`DebugBadgeVisibility`].
    pub fn debug_badge_is_wanted(&self) -> bool {
        self.debug_badge.is_shown()
    }

    pub(crate) fn accept_debug_badge(&mut self, visibility: DebugBadgeVisibility) {
        self.debug_badge = visibility;
    }

    /// Раздача сцен по сети: тумблер и последний факт приложения.
    pub fn scene_sharing(&self) -> &SceneSharing {
        &self.scene_sharing
    }

    /// Нажатие на тумблер «Share Scenes»: возвращает новое положение, о котором надо попросить приложение.
    pub(crate) fn tap_scene_sharing(&mut self) -> SceneSharingSwitch {
        self.scene_sharing.tap()
    }

    /// Положение тумблера, которое сообщило приложение (закреп запуска, экран поставлен заново). `false` — не менялось.
    pub(crate) fn restore_scene_sharing_switch(&mut self, switch: SceneSharingSwitch) -> bool {
        self.scene_sharing.restore_switch(switch)
    }

    /// Факт приложения о службе раздачи (положение тумблера он не меняет).
    pub(crate) fn accept_scene_sharing_status(&mut self, status: SceneSharingStatus) -> StatusVerdict {
        self.scene_sharing.accept_status(status)
    }

    /// Приложение сообщило действующее положение тумблера «Pause Preview».
    pub(crate) fn accept_preview_pause_fact(&mut self, switch: PausePreviewSwitch) {
        self.preview_pause = switch;
    }

    /// Просят ли раздача и тумблер «Pause Preview» вместе поставить камеру на паузу: раздача включена (НАМЕРЕНИЕ
    /// человека, а не статус «Ready») и пауза действует. Занятость камеры сюда не входит — её судит
    /// `ScreenState::camera_activity_wish`, который знает затвор и запись.
    pub fn sharing_asks_for_pause(&self) -> bool {
        self.scene_sharing.switch().is_on() && self.preview_pause.is_on()
    }

    /// Включена ли сетка.
    pub fn grid_is_on(&self) -> bool {
        self.framing_aids().grid == Aid::On
    }

    /// Включён ли уровень.
    pub fn level_is_on(&self) -> bool {
        self.framing_aids().level == Aid::On
    }

    /// Шаг и пределы EV, действующие сейчас.
    pub fn exposure_config(&self) -> ExposureConfig {
        match &self.snapshot {
            Some(snapshot) => fallback::exposure_config_of(&snapshot.settings.exposure),
            None => self.fallback.exposure,
        }
    }

    /// Секунды трёх слотов таймера, действующие сейчас.
    pub fn timer_config(&self) -> TimerConfig {
        match &self.snapshot {
            Some(snapshot) => fallback::timer_config_of(snapshot.settings.timer),
            None => self.fallback.timer,
        }
    }

    /// Сторона кнопки белого, действующая сейчас.
    pub fn white_button_side(&self) -> WhiteButtonSide {
        match &self.snapshot {
            Some(snapshot) => fallback::white_side_of(snapshot.settings.white.button_side),
            None => self.fallback.white_button_side,
        }
    }

    /// Формат основной картинки следующего снимка.
    pub fn primary_format(&self) -> PrimaryFormat {
        match &self.snapshot {
            Some(snapshot) => fallback::primary_format_of(snapshot.settings.photo.format),
            None => self.fallback.primary_format,
        }
    }

    /// Режим стабилизации видео из действующих настроек (до первого снимка — как у `VideoSettings::default()`).
    /// Дёшево, без клона всех настроек: нужен индикатору уровня каждый кадр.
    pub fn video_stabilization_mode(&self) -> video_contract::StabilizationMode {
        self.snapshot.as_ref().map_or_else(
            || settings_contract::VideoSettings::default().stabilization.mode,
            |snapshot| snapshot.settings.video.stabilization.mode,
        )
    }

    /// Действующие настройки видеорежима, включая живой быстрый выбор экрана VIDEO
    /// (до первого снимка — `VideoSettings::default()`).
    pub fn video(&self) -> settings_contract::VideoSettings {
        self.snapshot
            .as_ref()
            .map_or_else(settings_contract::VideoSettings::default, |snapshot| {
                snapshot.settings.video.clone()
            })
    }

    /// Доступность режима стабилизации на ЖИВОМ формате (быстрый выбор экрана VIDEO). Правило — у владельца
    /// настроек (`VideoSettings::stabilization_availability`), экран его только спрашивает.
    pub fn live_stabilization_availability(
        &self,
        mode: settings_contract::StabilizationMode,
    ) -> settings_contract::StabilizationAvailability {
        self.video().stabilization_availability(mode)
    }

    /// То же для умолчаний `Settings → Video`: судится по формату умолчаний, а не живому.
    pub fn default_stabilization_availability(
        &self,
        mode: settings_contract::StabilizationMode,
    ) -> settings_contract::StabilizationAvailability {
        self.video_defaults().stabilization_availability(mode)
    }

    /// Умолчания быстрых видео-переключателей из `Settings → Video` — их показывает страница настроек
    /// (до первого снимка — заводские). Живое значение — в [`Self::video`].
    pub fn video_defaults(&self) -> settings_contract::VideoQuickDefaults {
        self.snapshot
            .as_ref()
            .map_or_else(settings_contract::VideoQuickDefaults::default, |snapshot| {
                snapshot.settings.video_defaults
            })
    }

    /// Чего хочет от камеры ТОЛЬКО страница настроек: пока она открыта — паузы (решение 350). Общее пожелание экрана
    /// (с раздачей и занятостью камеры) — `ScreenState::camera_activity_wish`.
    pub fn camera_activity_wish(&self) -> CameraActivityWish {
        if self.route.is_open() {
            CameraActivityWish::PausedForSettings
        } else {
            CameraActivityWish::Live
        }
    }
}

#[cfg(test)]
mod video_view_tests {
    use std::sync::Arc;

    use settings_contract::{
        AppSettings, PersistenceState, SettingsGeneration, SettingsSnapshot, VideoQuickChoice, VideoQuickDefaults,
    };
    use video_contract::VideoResolution;

    use super::SettingsView;
    use crate::config::ScreenConfig;

    #[test]
    fn video_shows_the_live_value_and_video_defaults_shows_the_settings_default() {
        let mut view = SettingsView::new(&ScreenConfig::default());
        assert_eq!(
            view.video_defaults(),
            VideoQuickDefaults::default(),
            "до снимка — заводские умолчания"
        );

        let mut settings = AppSettings::default();
        settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
        settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P720));
        view.accept_snapshot(Arc::new(SettingsSnapshot {
            generation: SettingsGeneration::INITIAL,
            settings,
            persistence: PersistenceState::InMemoryOnly,
            warnings: Vec::new(),
        }));

        assert_eq!(view.video().resolution, VideoResolution::P720, "живой выбор экрана");
        assert_eq!(
            view.video_defaults().resolution,
            VideoResolution::P1080,
            "умолчание из Settings"
        );
    }
}
