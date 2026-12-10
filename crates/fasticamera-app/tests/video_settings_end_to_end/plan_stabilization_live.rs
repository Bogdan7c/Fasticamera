//! `Horizon` и ЖИВОЙ формат экрана камеры (решение владельца 10.12.2026: в `4K` только до `30 к/с`).
//!
//! Правило судит по формату, в котором реально пойдёт съёмка, то есть по живому формату экрана VIDEO, а не по формату
//! умолчаний `Settings → Video`: стенд запускается с умолчанием `4K60`, но человек переключил формат поповером на
//! экране съёмки и выбирает стабилизацию карточкой меню. Каждый тест доезжает до реальной записи и смотрит на то, с чем
//! рендер взведён, а не на значение в хранилище.

use camera_screen::tools::{ToolId, ToolOption};
use camera_screen::{Rejection, ScreenAction, VideoAlert};
use render_loop::viewfinder::StabilizationRequest;
use settings_contract::{SettingChange, VideoQuickChoice};
use video_contract::{StabilizationMode, StabilizationSettings, VideoFps, VideoResolution};

use super::stand::{RecordedClip, Stand};

/// Сколько кадров UI ждём, пока затвор вернётся на место после закрытия шторки.
const SHUTTER_SETTLE_UI_FRAMES: usize = 30;

/// Режим стабилизации из меню экрана VIDEO (живое значение, умолчание страницы не трогается): меню → карточка STAB →
/// вариант → закрыть шторку. Так выбирает человек; общий помощник для всех сквозных тестов стабилизации.
pub fn select_stabilization_in_menu(stand: &mut Stand, mode: StabilizationMode) {
    stand.send(ScreenAction::ControlsMenuOpenRequested);
    stand.send(ScreenAction::ControlsItemSelected(ToolId::Stabilization));
    stand.send(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(mode)));
    // Шторка закрывается кнопкой, как у пользователя: с открытой шторкой затвор поднят и запись не начать.
    stand.send(ScreenAction::ControlsMenuCloseRequested);
    // Затвор возвращается на место анимацией: тап до её конца попал бы мимо кнопки.
    stand.ui_frames(SHUTTER_SETTLE_UI_FRAMES);
}

/// Живой формат с поповера экрана VIDEO (умолчания `Settings → Video` не трогаются).
fn pick_live_format(stand: &mut Stand, resolution: VideoResolution, fps: VideoFps) {
    stand.send(ScreenAction::VideoFormatPillTapped);
    stand.send(ScreenAction::VideoResolutionSelected(resolution));
    stand.send(ScreenAction::VideoFpsSelected(fps));
    stand.send(ScreenAction::VideoFormatPillTapped);
}

/// Режим стабилизации, с которым рендер взведён под ролик; `None` — без стабилизации.
fn armed_mode(clip: &RecordedClip) -> Option<StabilizationMode> {
    match clip.armed.stabilization {
        StabilizationRequest::Off => None,
        StabilizationRequest::Active(config) => Some(config.mode),
    }
}

/// Стенд в режиме VIDEO: умолчания `4K60`, живой формат переключён поповером на `resolution × fps`.
fn stand_with_live_format(resolution: VideoResolution, fps: VideoFps) -> Stand {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    pick_live_format(&mut stand, resolution, fps);
    stand
}

#[test]
fn horizon_is_chosen_and_recorded_when_the_live_format_allows_it_although_the_defaults_are_4k60() {
    // 4K30 и 4K24 — граница правила; 1080p60 — частота выше 30, но не 4K (там Horizon доступен на любой частоте).
    for (resolution, fps) in [
        (VideoResolution::Uhd4K, VideoFps::Fps30),
        (VideoResolution::Uhd4K, VideoFps::Fps24),
        (VideoResolution::P1080, VideoFps::Fps60),
    ] {
        let mut stand = stand_with_live_format(resolution, fps);
        select_stabilization_in_menu(&mut stand, StabilizationMode::Horizon);

        let settings = stand.store.snapshot().settings.clone();
        assert_eq!(
            settings.video.stabilization.mode,
            StabilizationMode::Horizon,
            "{resolution:?} {fps:?}"
        );
        // Выбор карточки — живой: умолчания `Settings → Video` остаются заводскими.
        assert_eq!(
            settings.video_defaults.resolution,
            VideoResolution::Uhd4K,
            "{resolution:?} {fps:?}"
        );
        assert_eq!(settings.video_defaults.fps, VideoFps::Fps60, "{resolution:?} {fps:?}");
        assert_eq!(
            settings.video_defaults.stabilization,
            StabilizationSettings::default().mode,
            "{resolution:?} {fps:?}"
        );

        // Запись доезжает до кодера (защита взвода пропустила формат) и взведена именно с `Horizon`.
        let clip = stand.record_clip();
        assert_eq!(
            armed_mode(&clip),
            Some(StabilizationMode::Horizon),
            "{resolution:?} {fps:?}"
        );
        assert_eq!(clip.armed.fps, fps, "{resolution:?} {fps:?}: частота взведённого файла");
    }
}

#[test]
fn horizon_tap_in_live_4k60_is_refused_and_the_clip_keeps_standard() {
    let mut stand = stand_with_live_format(VideoResolution::Uhd4K, VideoFps::Fps60);
    let refusals_before = stand
        .screen_state()
        .rejections()
        .get(Rejection::StabilizationUnavailableForFormat);

    select_stabilization_in_menu(&mut stand, StabilizationMode::Horizon);

    assert_eq!(
        stand
            .screen_state()
            .rejections()
            .get(Rejection::StabilizationUnavailableForFormat),
        refusals_before + 1,
        "экран отказал в недоступном режиме"
    );
    assert_eq!(
        stand.store.snapshot().settings.video.stabilization.mode,
        StabilizationSettings::default().mode,
        "владельцу настроек недоступный выбор не ушёл"
    );
    let clip = stand.record_clip();
    assert_eq!(armed_mode(&clip), Some(StabilizationSettings::default().mode));
}

#[test]
fn a_format_change_to_4k60_moves_horizon_to_standard_with_a_notice_and_the_clip_follows() {
    let mut stand = stand_with_live_format(VideoResolution::Uhd4K, VideoFps::Fps30);
    select_stabilization_in_menu(&mut stand, StabilizationMode::Horizon);
    assert_eq!(stand.banner(), None, "пока формат допускает Horizon, плашки нет");

    // Человек вернул 4K60: владелец настроек переводит Horizon на Standard, экран сообщает об этом плашкой.
    pick_live_format(&mut stand, VideoResolution::Uhd4K, VideoFps::Fps60);
    stand.pump_until("плашка о переходе Horizon → Standard", |s| {
        matches!(s.banner(), Some((_, VideoAlert::HorizonUnavailableUsingStandard)))
    });
    assert_eq!(
        stand.store.snapshot().settings.video.stabilization.mode,
        StabilizationMode::Standard
    );

    let clip = stand.record_clip();
    assert_eq!(armed_mode(&clip), Some(StabilizationMode::Standard));
    assert_eq!(clip.armed.fps, VideoFps::Fps60);
}

/// Якорь для шага сценария `plan_stabilization`: живое изменение «с воздуха» (без открытой страницы настроек) настоящий
/// экран отвергает, поэтому сценарий обязан выбирать `Horizon` теми же действиями карточки меню, что и человек.
#[test]
fn a_live_setting_change_sent_with_settings_closed_is_refused_by_the_real_screen() {
    let mut stand = stand_with_live_format(VideoResolution::Uhd4K, VideoFps::Fps30);
    let refusals_before = stand.screen_state().rejections().get(Rejection::SettingsPageClosed);

    stand.send(ScreenAction::SettingChangeRequested(SettingChange::VideoQuick(
        VideoQuickChoice::Stabilization(StabilizationMode::Horizon),
    )));

    assert_eq!(
        stand.screen_state().rejections().get(Rejection::SettingsPageClosed),
        refusals_before + 1
    );
    assert_eq!(
        stand.store.snapshot().settings.video.stabilization.mode,
        StabilizationSettings::default().mode,
        "режим не сменился: на телефоне шаг сценария из-за этого ждал до таймаута"
    );
}
