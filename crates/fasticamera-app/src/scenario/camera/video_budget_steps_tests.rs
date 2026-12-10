//! Тесты подготовительных шагов `video-budget`: стабилизация плана нажимается строкой нужной страницы (а не соседней),
//! `Dual-Cam` подтверждается наблюдением, поповер формата берёт цель из плана.

use std::time::Duration;

use camera_screen::settings_page::RowIntent;
use camera_screen::tools::{ToolId, ToolOption};
use camera_screen::{ScreenAction, SettingsPage};
use render_loop::viewfinder::VideoProbeTargetExtent;
use settings_contract::{SettingChange, SettingItem, VideoQuickChoice};
use video_contract::{
    DualCamToggle, StabilizationSettings, VideoColorProfile, VideoFps, VideoResolution, stabilization_availability,
};

use super::super::video_ui_smoke_obs::TickObs;
use super::super::video_ui_smoke_steps_settings::{FormatPopover, FormatTarget};
use super::super::video_ui_smoke_test_support::armed_obs;
use super::super::video_ui_smoke_view::{RowOffer, SettingsPageView};
use super::*;
use crate::camera_screen_source::PanelKind;

const ALL_MODES: [StabilizationMode; 4] = [
    StabilizationMode::Off,
    StabilizationMode::Standard,
    StabilizationMode::Action,
    StabilizationMode::Horizon,
];

fn choose_row(mode: StabilizationMode) -> RowOffer {
    RowOffer {
        intent: RowIntent::Choose(SettingChange::VideoDefault(VideoQuickChoice::Stabilization(mode))),
        switch_on: None,
    }
}

/// Страницы настроек «как у экрана»: на странице выбора стабилизации есть строки всех четырёх режимов.
fn rows_of(page: SettingsPage) -> Vec<RowOffer> {
    match page {
        SettingsPage::Main => vec![RowOffer {
            intent: RowIntent::Open(SettingsPage::Video),
            switch_on: None,
        }],
        SettingsPage::Video => vec![RowOffer {
            intent: RowIntent::Open(SettingsPage::Choice(SettingItem::VideoStabilizationMode)),
            switch_on: None,
        }],
        SettingsPage::Choice(SettingItem::VideoStabilizationMode) => ALL_MODES.map(choose_row).to_vec(),
        _ => Vec::new(),
    }
}

/// Экран с настройками, отвечающий на действия шага ТАК ЖЕ, как настоящий редьюсер `camera-screen`
/// (`reduce::menu`, `reduce::settings`):
/// * `SettingChangeRequested` при закрытой странице настроек отвергается (`Rejection::SettingsPageClosed`);
/// * режим карточки `STAB` принимается только при открытом подменю этого инструмента и только если формат ЖИВЫХ
///   настроек его допускает (`Horizon` в `4K` на 50/60 к/с — отказ);
/// * принятый режим карточки уходит владельцу настроек как `VideoQuick` и сразу виден в живых настройках.
///
/// Подставной экран, принимающий всё подряд, и скрыл дефект шага: на телефоне `Horizon` до живых настроек не доходил.
/// Что отвергает настоящий экран, закреплено сквозным тестом `video_settings_end_to_end::plan_stabilization_live`.
struct SettingsPhone {
    obs: TickObs,
    pages: Vec<SettingsPage>,
    changes_sent: Vec<SettingChange>,
    /// Действия, которые экран отверг (владельцу настроек они не ушли).
    refused: Vec<ScreenAction>,
}

impl SettingsPhone {
    fn new() -> Self {
        Self {
            obs: armed_obs(),
            pages: Vec::new(),
            changes_sent: Vec::new(),
            refused: Vec::new(),
        }
    }

    /// Живой формат экрана (разрешение × частота): плашка, живые настройки и частота потока камеры согласны.
    fn with_live_format(mut self, resolution: VideoResolution, fps: VideoFps) -> Self {
        let ui = self.obs.ui.as_mut().expect("ui");
        ui.live.resolution = resolution;
        ui.live.fps = fps;
        ui.pill.effective_resolution = resolution;
        ui.pill.effective_fps = fps;
        self.obs.stream_fps = Some(fps.as_u32());
        // Взведённый путь рендера идёт в размере живого разрешения.
        let (width, height) = match resolution {
            VideoResolution::Uhd4K => (3840, 2160),
            VideoResolution::P1080 => (1920, 1080),
            VideoResolution::P720 => (1280, 720),
        };
        self.obs.probe.as_mut().expect("probe").extent = Some(VideoProbeTargetExtent { width, height });
        self
    }

    /// Применяет `mode` из карточки `STAB`, если живой формат его допускает; иначе экран отказывает.
    fn apply_stabilization_option(&mut self, action: ScreenAction, mode: StabilizationMode) {
        let ui = self.obs.ui.as_mut().expect("ui");
        let available = stabilization_availability(mode, ui.live.resolution, ui.live.fps).is_available();
        if self.obs.screen.state.panel != PanelKind::Submenu || !available {
            self.refused.push(action);
            return;
        }
        ui.live.stabilization.mode = mode;
        self.changes_sent
            .push(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(mode)));
    }

    fn tick(&mut self, step: &mut dyn SmokeStep) -> Poll {
        let mut cmds = Cmds::default();
        let poll = step.poll(&self.obs, &mut cmds);
        for action in cmds.actions {
            match action {
                ScreenAction::ControlsMenuOpenRequested => self.obs.screen.state.panel = PanelKind::ControlsMenu,
                ScreenAction::ControlsItemSelected(ToolId::Settings)
                    if self.obs.screen.state.panel == PanelKind::ControlsMenu =>
                {
                    self.obs.screen.state.panel = PanelKind::Closed;
                    self.obs.screen.state.settings_open = true;
                    self.pages = vec![SettingsPage::Main];
                }
                ScreenAction::ControlsItemSelected(ToolId::Stabilization)
                    if self.obs.screen.state.panel == PanelKind::ControlsMenu =>
                {
                    self.obs.screen.state.panel = PanelKind::Submenu;
                }
                ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(mode)) => {
                    self.apply_stabilization_option(action, mode);
                }
                ScreenAction::ControlsMenuCloseRequested => self.obs.screen.state.panel = PanelKind::Closed,
                ScreenAction::SettingsPagePushed(page) => self.pages.push(page),
                ScreenAction::SettingsBackRequested => {
                    self.pages.pop();
                    self.obs.screen.state.settings_open = !self.pages.is_empty();
                }
                ScreenAction::SettingChangeRequested(change) if !self.obs.screen.state.settings_open => {
                    // `Rejection::SettingsPageClosed`: с закрытой страницей настроек выбор пункта не принимается.
                    self.refused.push(ScreenAction::SettingChangeRequested(change));
                }
                ScreenAction::SettingChangeRequested(change) => {
                    if let SettingChange::VideoDefault(VideoQuickChoice::Stabilization(mode)) = &change {
                        self.obs.ui.as_mut().expect("ui").live.stabilization.mode = *mode;
                    }
                    self.changes_sent.push(change);
                }
                other => panic!("лишнее действие {other:?}"),
            }
        }
        self.obs.ui.as_mut().expect("ui").page = self.pages.last().map(|page| SettingsPageView {
            page: *page,
            rows: rows_of(*page),
        });
        poll
    }

    fn run(&mut self, step: &mut dyn SmokeStep) -> Poll {
        for _ in 0..60 {
            self.obs.now += Duration::from_millis(400);
            let poll = self.tick(step);
            if poll != Poll::Wait {
                return poll;
            }
        }
        Poll::Wait
    }
}

#[test]
fn each_stabilization_mode_is_chosen_by_its_own_row_and_by_no_other() {
    for mode in ALL_MODES {
        let mut step = PlanStabilization::new(mode);
        // 4K30 — формат плана, на котором доступны все четыре режима.
        let mut phone = SettingsPhone::new().with_live_format(VideoResolution::Uhd4K, VideoFps::Fps30);

        let poll = phone.run(&mut step);

        assert!(matches!(poll, Poll::Done(_)), "{mode:?}: {poll:?}");
        assert!(
            phone.refused.is_empty(),
            "{mode:?}: экран отверг действия шага: {:?}",
            phone.refused
        );
        // `Horizon` страница умолчаний не предлагает при формате по умолчанию (4K60): его выбирает карточка экрана VIDEO,
        // то есть живое значение; остальные режимы — строки страницы `Settings → Video`.
        let expected = match mode {
            StabilizationMode::Horizon => SettingChange::VideoQuick(VideoQuickChoice::Stabilization(mode)),
            _ => SettingChange::VideoDefault(VideoQuickChoice::Stabilization(mode)),
        };
        assert_eq!(
            phone.changes_sent,
            [expected],
            "{mode:?}: должна уйти ровно одна смена, ровно этого режима"
        );
        assert_eq!(phone.obs.ui.as_ref().expect("ui").live.stabilization.mode, mode);
        assert!(
            !phone.obs.screen.state.settings_open,
            "{mode:?}: настройки закрыты, камера живая"
        );
    }
}

/// Живые форматы плана, на которых `Horizon` доступен (решение владельца 10.12.2026): `4K` до 30 к/с и `1080p` на любой
/// частоте. Шаг обязан довести режим до ЖИВЫХ настроек карточкой экрана VIDEO, а не «с воздуха».
#[test]
fn horizon_is_chosen_through_the_card_on_every_live_format_that_allows_it() {
    for (resolution, fps) in [
        (VideoResolution::Uhd4K, VideoFps::Fps30),
        (VideoResolution::Uhd4K, VideoFps::Fps24),
        (VideoResolution::P1080, VideoFps::Fps60),
    ] {
        let mut step = PlanStabilization::new(StabilizationMode::Horizon);
        let mut phone = SettingsPhone::new().with_live_format(resolution, fps);

        let poll = phone.run(&mut step);

        assert!(matches!(poll, Poll::Done(_)), "{resolution:?} {fps:?}: {poll:?}");
        assert!(phone.refused.is_empty(), "{resolution:?} {fps:?}: {:?}", phone.refused);
        assert_eq!(
            phone.changes_sent,
            [SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
                StabilizationMode::Horizon
            ))],
            "{resolution:?} {fps:?}: живое изменение карточки, умолчание страницы не трогается"
        );
        assert_eq!(
            phone.obs.ui.as_ref().expect("ui").live.stabilization.mode,
            StabilizationMode::Horizon
        );
        assert_eq!(
            phone.obs.screen.state.panel,
            PanelKind::Closed,
            "меню закрыто, камера живая"
        );
    }
}

/// Тот же шаг, но живой формат 4K60: экран `Horizon` не принимает, и шаг не делает вид, что режим включился.
#[test]
fn horizon_step_does_not_pretend_when_the_live_4k60_format_refuses_it() {
    let mut step = PlanStabilization::new(StabilizationMode::Horizon);
    let mut phone = SettingsPhone::new().with_live_format(VideoResolution::Uhd4K, VideoFps::Fps60);

    assert_eq!(
        phone.run(&mut step),
        Poll::Wait,
        "режим не принят, шаг ждёт до таймаута стадии"
    );

    assert_eq!(
        phone.refused,
        [ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(
            StabilizationMode::Horizon
        ))]
    );
    assert!(phone.changes_sent.is_empty(), "владельцу настроек ничего не ушло");
    assert_eq!(
        phone.obs.ui.as_ref().expect("ui").live.stabilization.mode,
        StabilizationSettings::default().mode
    );
}

#[test]
fn stabilization_step_waits_for_the_rearmed_path_instead_of_recording_on_a_stale_one() {
    let mut step = PlanStabilization::new(StabilizationMode::Action);
    let mut phone = SettingsPhone::new();
    // Путь после смены стабилизации пересобирается: до взвода шаг не завершён.
    phone.obs.probe = Some(super::super::video_ui_smoke_test_support::probe(
        render_loop::viewfinder::VideoPathPhase::Disarmed,
        5,
    ));

    assert_eq!(phone.run(&mut step), Poll::Wait);
    assert_eq!(phone.changes_sent.len(), 1, "смена сделана, но шаг не завершён");

    phone.obs.probe = Some(super::super::video_ui_smoke_test_support::probe(
        render_loop::viewfinder::VideoPathPhase::Armed,
        5,
    ));
    assert!(matches!(phone.tick(&mut step), Poll::Done(_)));
}

#[test]
fn dual_cam_on_is_done_only_when_settings_screen_and_viewfinder_agree_and_the_rate_is_within_the_ceiling() {
    let mut step = PlanDualCam::new(DualCamAim::Enable);
    let mut cmds = Cmds::default();
    let mut observation = armed_obs();
    observation.ui.as_mut().expect("ui").pill.effective_fps = VideoFps::Fps30;

    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait);
    assert_eq!(cmds.actions, [ScreenAction::DualCamToggled(DualCamToggle::On)]);

    // Настройки включены, а карточки на экране ещё нет.
    {
        let ui = observation.ui.as_mut().expect("ui");
        ui.live.dual_cam.enabled = DualCamToggle::On;
        ui.pip.enabled = true;
    }
    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait, "карточки PiP ещё нет");

    observation.ui.as_mut().expect("ui").pip.center_surface_fraction = Some((0.8, 0.2));
    assert!(matches!(step.poll(&observation, &mut cmds), Poll::Done(_)));
    assert_eq!(cmds.actions.len(), 1, "переключение нажато один раз");

    // Плашка обещает 60 в Dual-Cam: это провал с числом, а не молчаливое ожидание.
    let mut too_fast = observation.clone();
    too_fast.ui.as_mut().expect("ui").pill.effective_fps = VideoFps::Fps60;
    assert!(matches!(step.poll(&too_fast, &mut cmds), Poll::Fail(reason) if reason.contains("> 30")));
}

#[test]
fn dual_cam_off_waits_until_the_card_is_gone_and_the_setting_is_off() {
    let mut step = PlanDualCam::new(DualCamAim::Disable);
    let mut cmds = Cmds::default();
    let mut observation = armed_obs();
    {
        let ui = observation.ui.as_mut().expect("ui");
        ui.live.dual_cam.enabled = DualCamToggle::On;
        ui.pip.enabled = true;
    }

    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait);
    assert_eq!(cmds.actions, [ScreenAction::DualCamToggled(DualCamToggle::Off)]);
    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait, "карточка ещё на экране");

    {
        let ui = observation.ui.as_mut().expect("ui");
        ui.live.dual_cam.enabled = DualCamToggle::Off;
        ui.pip.enabled = false;
    }
    assert!(matches!(step.poll(&observation, &mut cmds), Poll::Done(_)));
}

#[test]
fn format_popover_takes_its_target_from_the_plan_not_from_4k60() {
    let target = FormatTarget {
        resolution: VideoResolution::P1080,
        fps: VideoFps::Fps30,
        color: VideoColorProfile::Hdr10Hlg,
    };
    let mut step = FormatPopover::for_target("plan_format", target);
    let mut cmds = Cmds::default();
    let mut observation = armed_obs();

    assert_eq!(step.name(), "plan_format");
    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait);
    observation.screen.state.panel = PanelKind::VideoFormatPopover;
    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait);

    assert_eq!(
        cmds.actions,
        [
            ScreenAction::VideoFormatPillTapped,
            ScreenAction::VideoResolutionSelected(VideoResolution::P1080),
            ScreenAction::VideoFpsSelected(VideoFps::Fps30),
            ScreenAction::VideoColorProfileSelected(VideoColorProfile::Hdr10Hlg),
            ScreenAction::VideoFormatPillTapped,
        ]
    );
    // Поповер закрыт, но формат остаётся 4K60 SDR: шаг ждёт, а не объявляет успех.
    observation.screen.state.panel = PanelKind::Closed;
    assert_eq!(step.poll(&observation, &mut cmds), Poll::Wait);
}

#[test]
fn format_popover_fails_with_the_live_format_in_the_reason_when_the_plan_format_is_never_accepted() {
    let target = FormatTarget {
        resolution: VideoResolution::P720,
        fps: VideoFps::Fps24,
        color: VideoColorProfile::LogAcescct,
    };
    let mut step = FormatPopover::for_target("plan_format", target);
    let mut cmds = Cmds::default();
    let mut observation = armed_obs();
    step.poll(&observation, &mut cmds);
    observation.screen.state.panel = PanelKind::VideoFormatPopover;
    step.poll(&observation, &mut cmds);
    observation.screen.state.panel = PanelKind::Closed;

    assert_eq!(
        step.poll(&observation, &mut cmds),
        Poll::Wait,
        "первые секунды выбор ещё доходит"
    );
    observation.now += Duration::from_secs(6);
    match step.poll(&observation, &mut cmds) {
        Poll::Fail(reason) => {
            assert!(reason.contains("не принят"), "{reason}");
            assert!(reason.contains("Uhd4K"), "причина называет живой формат: {reason}");
        }
        other => panic!("ожидался провал, а не {other:?}"),
    }
}

#[test]
fn the_default_format_popover_keeps_its_name_and_its_4k60_sdr_target() {
    let mut step = FormatPopover::new();
    let mut cmds = Cmds::default();
    let mut observation = armed_obs();
    step.poll(&observation, &mut cmds);
    observation.screen.state.panel = PanelKind::VideoFormatPopover;
    step.poll(&observation, &mut cmds);

    assert_eq!(step.name(), "format_popover_4k60");
    assert!(
        cmds.actions
            .contains(&ScreenAction::VideoResolutionSelected(VideoResolution::Uhd4K))
    );
    assert!(cmds.actions.contains(&ScreenAction::VideoFpsSelected(VideoFps::Fps60)));
}
