//! `Preserve Settings`: быстрые правки экрана VIDEO переживают перезапуск или откатываются к умолчаниям из `Settings`
//! по тумблеру группы. Проверяется итоговый ПЛАН записи после настоящего перезапуска стенда на файле настроек.

use std::path::Path;

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_screen::settings_page::ToggleTarget;
use camera_screen::tools::{ToolId, ToolOption};
use camera_screen::{ScreenAction, SettingsPage};
use render_loop::viewfinder::StabilizationRequest;
use ui_kit::list::SwitchState;
use video_contract::{StabilizationMode, StabilizationSettings, VideoColorProfile, VideoFps, VideoResolution};

use super::expect::{Color, DEFAULT_TRACK, Track, assert_track};
use super::stand::{Stand, StandConfig};

/// Сколько кадров UI ждём, пока затвор вернётся на место после закрытия шторки.
const SHUTTER_SETTLE_UI_FRAMES: usize = 30;

/// Файловое хранилище в своём каталоге; запись на диск без задержек, чтобы перезапуск видел последние правки.
fn open_file_store(dir: &Path) -> SettingsStore {
    let config = StoreConfig {
        mode: StoreMode::File,
        min_write_interval_ms: 0,
        ..StoreConfig::default()
    };
    SettingsStore::open(dir, &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("файл настроек открывается")
        .store
}

/// «Выключить приложение»: дописать настройки на диск и уронить стенд (служба и экран гасятся).
fn shut_down(stand: Stand) {
    stand.store.write_pending_now();
    // Запись на диск идёт отдельным потоком хранилища: даём ему закончить до перезапуска.
    std::thread::sleep(std::time::Duration::from_millis(100));
    drop(stand);
}

/// Режим стабилизации из меню экрана VIDEO (живое значение, умолчание страницы не трогается).
fn select_stabilization_in_menu(stand: &mut Stand, mode: StabilizationMode) {
    stand.send(ScreenAction::ControlsMenuOpenRequested);
    stand.send(ScreenAction::ControlsItemSelected(ToolId::Stabilization));
    stand.send(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(mode)));
    // Шторка закрывается кнопкой, как у пользователя: с открытой шторкой затвор поднят и запись не начать.
    stand.send(ScreenAction::ControlsMenuCloseRequested);
    // Затвор возвращается на место анимацией: тап до её конца попал бы мимо кнопки.
    stand.ui_frames(SHUTTER_SETTLE_UI_FRAMES);
}

fn stabilization_mode_of(clip: &super::stand::RecordedClip) -> Option<StabilizationMode> {
    match clip.armed.stabilization {
        StabilizationRequest::Off => None,
        StabilizationRequest::Active(config) => Some(config.mode),
    }
}

#[test]
fn keep_and_reset_groups_decide_which_quick_choices_reach_the_next_launch_plan() {
    let dir = std::env::temp_dir().join(format!("fasticamera-video-preserve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Запуск 1 (тумблеры по умолчанию: формат — Keep, цвет и стабилизация — Reset): правим живые значения экрана.
    let mut first = Stand::start_with(StandConfig {
        store: Some(open_file_store(&dir)),
        ..StandConfig::default()
    });
    first.enter_video_mode();
    first.send(ScreenAction::VideoFormatPillTapped);
    first.send(ScreenAction::VideoResolutionSelected(VideoResolution::P1080));
    first.send(ScreenAction::VideoFpsSelected(VideoFps::Fps30));
    first.send(ScreenAction::VideoColorProfileSelected(VideoColorProfile::LogAcescct));
    first.send(ScreenAction::VideoFormatPillTapped);
    select_stabilization_in_menu(&mut first, StabilizationMode::Off);
    let session_one = first.record_clip();
    assert_track(
        &session_one,
        Track {
            width: 1920,
            height: 1080,
            fps: 30,
            color: Color::Log,
            bitrate_kbps: 18_000,
            ..DEFAULT_TRACK
        },
    );
    assert_eq!(
        stabilization_mode_of(&session_one),
        None,
        "в сессии 1 стабилизация выключена"
    );
    shut_down(first);

    // Запуск 2: формат (Keep) пережил — 1080p30; цвет (Reset) вернулся к SDR; стабилизация (Reset) — к умолчанию.
    let mut second = Stand::start_with(StandConfig {
        store: Some(open_file_store(&dir)),
        ..StandConfig::default()
    });
    second.enter_video_mode();
    let session_two = second.record_clip();
    assert_track(
        &session_two,
        Track {
            width: 1920,
            height: 1080,
            fps: 30,
            color: Color::Sdr,
            bitrate_kbps: 14_000,
            ..DEFAULT_TRACK
        },
    );
    assert_eq!(
        stabilization_mode_of(&session_two),
        Some(StabilizationSettings::default().mode),
        "Reset: стабилизация вернулась к умолчанию"
    );

    // Переворачиваем тумблеры на странице: формат — Reset, цвет и стабилизация — Keep; снова правим живые значения.
    second.change_settings(|s| {
        s.set_toggle(SettingsPage::Video, ToggleTarget::PreserveVideoFormat, SwitchState::Off);
        s.set_toggle(SettingsPage::Video, ToggleTarget::PreserveVideoColor, SwitchState::On);
        s.set_toggle(
            SettingsPage::Video,
            ToggleTarget::PreserveVideoStabilization,
            SwitchState::On,
        );
    });
    second.send(ScreenAction::VideoFormatPillTapped);
    second.send(ScreenAction::VideoColorProfileSelected(VideoColorProfile::LogAcescct));
    second.send(ScreenAction::VideoFormatPillTapped);
    select_stabilization_in_menu(&mut second, StabilizationMode::Off);
    shut_down(second);

    // Запуск 3: формат (Reset) — умолчание 4K60; цвет (Keep) — LOG; стабилизация (Keep) — выключена.
    let mut third = Stand::start_with(StandConfig {
        store: Some(open_file_store(&dir)),
        ..StandConfig::default()
    });
    third.enter_video_mode();
    let session_three = third.record_clip();
    assert_track(
        &session_three,
        Track {
            color: Color::Log,
            bitrate_kbps: 60_000,
            ..DEFAULT_TRACK
        },
    );
    assert_eq!(
        stabilization_mode_of(&session_three),
        None,
        "Keep: стабилизация осталась выключенной"
    );
    drop(third);
    let _ = std::fs::remove_dir_all(&dir);
}
