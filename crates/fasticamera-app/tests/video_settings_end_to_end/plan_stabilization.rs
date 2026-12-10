//! Стабилизация, `Auto Low Light FPS`, `Lock Camera` и звуки старта/стопа: настройки страницы → видеопуть рендера,
//! команды движку и поведение камеры во время записи.

use camera_contract::three_a::VideoAutoLowLightFps;
use camera_contract::zoom::VideoLensLockPolicy;
use camera_screen::SettingsPage;
use camera_screen::settings_page::{SliderTarget, ToggleTarget};
use render_loop::viewfinder::{StabilizationRequest, VideoStabilizationAttachConfig};
use settings_contract::{SettingChange, SettingItem, VideoQuickChoice};
use ui_kit::list::SwitchState;
use video_contract::{PanResponseCurve, StabilizationMode, VideoFps};
use video_stabilization::{StabilizationLatencyBudgets, look_ahead_frames};

use super::stand::{Stand, WAIT};

const STABILIZATION_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoStabilizationMode);
const PAN_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoStabilizationPanResponse);
const FPS_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoFps);

/// Чувствительность, которую вводит тест (не умолчание, чтобы правка была заметна).
const TEST_SENSITIVITY: u8 = 85;

fn active_config(clip: &super::stand::RecordedClip) -> VideoStabilizationAttachConfig {
    match clip.armed.stabilization {
        StabilizationRequest::Active(config) => config,
        StabilizationRequest::Off => panic!("видеопуть взведён без стабилизации"),
    }
}

/// `Horizon` в 4K доступен только до 30 к/с (решение владельца 10.12.2026), а умолчание стенда — 4K60: перед выбором
/// `Horizon` страница умолчаний переводится на 4K30, иначе строки `Horizon` на ней нет.
fn choose_4k30(stand: &mut Stand) {
    stand.open_subpage(SettingsPage::Video, FPS_PAGE);
    stand.choose(
        FPS_PAGE,
        SettingChange::VideoDefault(VideoQuickChoice::Fps(VideoFps::Fps30)),
    );
    stand.back();
}

fn choose_stabilization(stand: &mut Stand, mode: StabilizationMode) {
    stand.open_subpage(SettingsPage::Video, STABILIZATION_PAGE);
    stand.choose(
        STABILIZATION_PAGE,
        SettingChange::VideoDefault(VideoQuickChoice::Stabilization(mode)),
    );
    stand.back();
}

#[test]
fn stabilization_mode_sensitivity_and_pan_response_reach_the_armed_render_path() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    let action = stand.change_settings_and_record(|s| {
        choose_stabilization(s, StabilizationMode::Action);
        s.enter_number(
            SliderTarget::VideoStabilizationSensitivity,
            &TEST_SENSITIVITY.to_string(),
        );
        s.open_subpage(SettingsPage::Video, PAN_PAGE);
        s.choose(
            PAN_PAGE,
            SettingChange::VideoStabilizationPanResponse(PanResponseCurve::LockedHold),
        );
    });
    let config = active_config(&action);
    assert_eq!(config.mode, StabilizationMode::Action);
    assert_eq!(config.sensitivity.value(), TEST_SENSITIVITY);
    assert_eq!(config.pan_response, PanResponseCurve::LockedHold);
    // Глубина look-ahead — бюджет задержки режима (стенд запускается с бюджетами по умолчанию) при частоте
    // взведённого файла: `Action` при 60 к/с — 133 мс = 8 кадров, а не прежние «три кадра на любой режим».
    assert_eq!(
        config.look_ahead_frames,
        look_ahead_frames(
            StabilizationMode::Action,
            action.armed.fps,
            StabilizationLatencyBudgets::DEFAULT
        )
    );
    assert_eq!(config.latency_budgets, StabilizationLatencyBudgets::DEFAULT);

    let horizon = stand.change_settings_and_record(|s| {
        choose_4k30(s);
        choose_stabilization(s, StabilizationMode::Horizon);
    });
    let config = active_config(&horizon);
    assert_eq!(config.mode, StabilizationMode::Horizon);
    assert_eq!(
        config.look_ahead_frames,
        look_ahead_frames(
            StabilizationMode::Horizon,
            horizon.armed.fps,
            StabilizationLatencyBudgets::DEFAULT
        )
    );
    // Чувствительность и реакция на панораму — отдельные настройки: смена режима их не сбрасывает.
    assert_eq!(config.sensitivity.value(), TEST_SENSITIVITY);
    assert_eq!(config.pan_response, PanResponseCurve::LockedHold);

    let off = stand.change_settings_and_record(|s| choose_stabilization(s, StabilizationMode::Off));
    assert_eq!(
        off.armed.stabilization,
        StabilizationRequest::Off,
        "без стабилизации видеопуть работает без look-ahead и варпа"
    );
}

#[test]
fn auto_low_light_fps_tells_the_engine_the_floor_that_matches_the_file_rate() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    assert!(
        stand
            .low_light_commands
            .lock()
            .unwrap()
            .iter()
            .all(|command| *command == VideoAutoLowLightFps::Off),
        "пока настройка не тронута, движку уходит только «выключено»: {:?}",
        stand.low_light_commands.lock().unwrap()
    );

    let last_command = |stand: &Stand| *stand.low_light_commands.lock().unwrap().last().expect("команда движку");

    // 60 к/с → нижняя граница 30.
    stand.change_settings(|s| s.set_toggle(SettingsPage::Video, ToggleTarget::VideoAutoLowLightFps, SwitchState::On));
    assert_eq!(
        last_command(&stand),
        VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 }
    );

    // 50 к/с → 25; 30 к/с → 24; 24 к/с снижать некуда → Off. Частота файла меняется на странице умолчаний.
    for (fps, expected) in [
        (VideoFps::Fps50, VideoAutoLowLightFps::AllowDropTo { floor_fps: 25 }),
        (VideoFps::Fps30, VideoAutoLowLightFps::AllowDropTo { floor_fps: 24 }),
        (VideoFps::Fps24, VideoAutoLowLightFps::Off),
    ] {
        stand.change_settings(|s| {
            s.open_subpage(SettingsPage::Video, FPS_PAGE);
            s.choose(FPS_PAGE, SettingChange::VideoDefault(VideoQuickChoice::Fps(fps)));
        });
        assert_eq!(last_command(&stand), expected, "частота файла {fps:?}");
    }

    // Возвращаем 60 к/с — граница 30 вернулась; выключатель гасит снижение совсем.
    stand.change_settings(|s| {
        s.open_subpage(SettingsPage::Video, FPS_PAGE);
        s.choose(
            FPS_PAGE,
            SettingChange::VideoDefault(VideoQuickChoice::Fps(VideoFps::Fps60)),
        );
    });
    assert_eq!(
        last_command(&stand),
        VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 }
    );
    stand.change_settings(|s| {
        s.set_toggle(
            SettingsPage::Video,
            ToggleTarget::VideoAutoLowLightFps,
            SwitchState::Off,
        )
    });
    assert_eq!(last_command(&stand), VideoAutoLowLightFps::Off);
}

#[test]
fn lock_camera_locks_the_rear_lens_only_while_recording_and_only_when_enabled() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // Выключено (умолчание): запись объектив не блокирует.
    stand.start_clip();
    let during_off = stand.handle.status();
    assert!(!during_off.lens.rear_lens_locked);
    assert_eq!(during_off.lens.video_lens_lock, VideoLensLockPolicy::Unlocked);
    stand.stop_clip();

    // Включено на странице: на время записи задний объектив заперт, после стопа отпущен.
    stand.change_settings(|s| s.set_toggle(SettingsPage::Video, ToggleTarget::VideoLockCamera, SwitchState::On));
    stand.start_clip();
    let locked = stand
        .handle
        .wait_until_status(WAIT, |status| status.lens.rear_lens_locked)
        .expect("задний объектив заперт на время записи");
    assert_eq!(locked.lens.video_lens_lock, VideoLensLockPolicy::LockRearLens);
    stand.stop_clip();
    let unlocked = stand
        .handle
        .wait_until_status(WAIT, |status| !status.lens.rear_lens_locked)
        .expect("после стопа объектив отпущен");
    assert_eq!(unlocked.lens.video_lens_lock, VideoLensLockPolicy::Unlocked);
}

#[test]
fn record_sound_setting_decides_whether_start_and_stop_sounds_play() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    let sound_events = |stand: &Stand| {
        stand
            .platform
            .events()
            .into_iter()
            .filter(|event| event.starts_with("sound:"))
            .collect::<Vec<_>>()
    };

    // По умолчанию звуки включены: старт слышен до открытия кодера, стоп — после финализации.
    stand.record_clip();
    assert_eq!(sound_events(&stand), ["sound:video_start", "sound:video_stop"]);

    // Выключено на странице: следующий ролик беззвучен (хаптика остаётся, но звуков нет).
    stand.change_settings(|s| s.set_toggle(SettingsPage::Video, ToggleTarget::VideoRecordSound, SwitchState::Off));
    stand.record_clip();
    assert_eq!(
        sound_events(&stand),
        ["sound:video_start", "sound:video_stop"],
        "второй ролик не добавил звуков"
    );
}
