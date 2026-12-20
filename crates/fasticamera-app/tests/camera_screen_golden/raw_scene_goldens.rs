//! RAW-сцена на экране камеры (sim-04, FR70, FR85, FR90) на настоящем рендере: пилюля готовности «RAW · N s» в покое,
//! разгон, полезная часть, баннер конца и страница `Debug` с включённым тумблером «RAW Scene».
//!
//! Экран сцену не снимает: он показывает факты, которые ему сообщило приложение (`VideoFacts::raw_scene*`). Поэтому тут
//! доказывается видимое: чем кадр сцены отличается от кадра обычной записи и что остальные виджеты (затвор, таймер)
//! остаются на своих местах.

use camera_screen::{
    RawSceneEndReason, RawSceneFacts, RawScenePhase, RawSceneReadiness, ScreenAction, SettingsPage, VideoCommandId,
    VideoCommandKind, VideoCommandSubmission, VideoFacts, VideoRecorderEvent, VideoRecorderUpdate,
};
use settings_contract::RawSceneSwitch;
use video_contract::{RecordingState, SpaceStatus};

use crate::driver::{HEIGHT_PX, SETTLE_MS, ScreenDriver, WIDTH_PX};
use crate::golden_files::check_golden;
use crate::render_rig::Snapshot;
use crate::settings_page_goldens::{driver_with_page, yellow_switch_centers_px};
use crate::video_goldens::{render_video, video_facts, video_idle_driver};
use crate::{Window, with_rig};

/// Канал, на который два кадра должны отличаться, чтобы пиксель считался изменённым (шум округления рендера ниже).
const CHANGED_PIXEL_THRESHOLD: f32 = 2.0 / 255.0;
/// Ёмкость полезной части в покое: 19 с при 60 к/с (предел 18 ГБ).
const IDLE_CAPACITY_US: u64 = 19_000_000;

fn armed_facts(recording_state: RecordingState) -> VideoFacts {
    VideoFacts {
        raw_scene_readiness: RawSceneReadiness::Armed {
            useful_capacity_us: IDLE_CAPACITY_US,
        },
        ..video_facts(recording_state, SpaceStatus::Ok, 4800)
    }
}

fn scene_facts(phase: RawScenePhase, useful_remaining_us: u64) -> VideoFacts {
    VideoFacts {
        raw_scene: Some(RawSceneFacts {
            phase,
            useful_remaining_us,
        }),
        // Во время сцены места видео нет: оценки «осталось на видео» драйвер не даёт.
        space_estimate: None,
        ..armed_facts(RecordingState::Recording)
    }
}

fn driver_with(facts: VideoFacts) -> ScreenDriver {
    let mut driver = video_idle_driver();
    driver.act(ScreenAction::VideoFactsChanged(facts));
    driver.run(SETTLE_MS);
    driver
}

/// Охватывающий прямоугольник пикселей, которыми два кадра различаются; `None` — кадры одинаковы.
fn changed_bounds(a: &Snapshot, b: &Snapshot) -> Option<Window> {
    let mut bounds: Option<Window> = None;
    for y in 0..HEIGHT_PX {
        for x in 0..WIDTH_PX {
            let (left, right) = (a.at(x, y), b.at(x, y));
            if (0..3).any(|channel| (left[channel] - right[channel]).abs() > CHANGED_PIXEL_THRESHOLD) {
                bounds = Some(match bounds {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    bounds
}

#[test]
fn raw_scene_idle_adds_a_readiness_pill_in_the_top_zone_and_nothing_else() {
    with_rig(|rig| {
        // Базовый кадр проходит ту же цепочку (те же факты и то же время), но без готовности к сцене.
        let plain = render_video(
            rig,
            &driver_with(video_facts(RecordingState::Idle, SpaceStatus::Ok, 4800)),
        );
        let armed_driver = driver_with(armed_facts(RecordingState::Idle));
        let armed = render_video(rig, &armed_driver);

        check_golden("raw_scene_idle", &armed);
        let (x0, _, x1, y1) = changed_bounds(&plain, &armed).expect("готовность к сцене меняет кадр");
        assert!(
            y1 < HEIGHT_PX / 4,
            "пилюля готовности — в верхней зоне экрана, а изменения до {y1} px"
        );
        assert!(x1 - x0 < WIDTH_PX * 2 / 3, "пилюля небольшая: {} px шириной", x1 - x0);
    });
}

#[test]
fn raw_scene_warm_up_and_useful_part_differ_and_keep_the_shutter_in_place() {
    with_rig(|rig| {
        let warming = driver_with(scene_facts(
            RawScenePhase::WarmingUp {
                remaining_us: 1_800_000,
            },
            IDLE_CAPACITY_US,
        ));
        let warming_shot = render_video(rig, &warming);
        let recording = driver_with(scene_facts(RawScenePhase::Recording, 12_400_000));
        let recording_shot = render_video(rig, &recording);

        assert!(
            changed_bounds(&warming_shot, &recording_shot).is_some(),
            "разгон и полезная часть выглядят по-разному: человек видит, когда можно начинать движение"
        );
        // Затвор в обоих состояниях — стоп-квадрат на своём месте (как у обычной записи).
        let plain_recording = driver_with(armed_facts(RecordingState::Recording));
        let plain_shot = render_video(rig, &plain_recording);
        let shutter_window: Window = (380, 2000, 700, 2330);
        assert!(
            warming_shot.mean_difference_in(&plain_shot, shutter_window) < 0.01,
            "затвор во время сцены не сдвинут"
        );
        check_golden("raw_scene_warming_up", &warming_shot);
        check_golden("raw_scene_recording", &recording_shot);
    });
}

#[test]
fn raw_scene_end_banners_are_shown_for_automatic_ends_and_a_normal_stop_shows_none() {
    with_rig(|rig| {
        let mut size_limit = driver_with(armed_facts(RecordingState::Idle));
        let before = render_video(rig, &size_limit);
        size_limit.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
            events: vec![VideoRecorderEvent::RawSceneEnded {
                reason: RawSceneEndReason::SizeLimit,
            }],
            snapshot: None,
        }));
        size_limit.run(SETTLE_MS);
        let size_limit_shot = render_video(rig, &size_limit);
        assert!(
            changed_bounds(&before, &size_limit_shot).is_some(),
            "предел объёма даёт баннер"
        );

        let mut stopped = driver_with(armed_facts(RecordingState::Idle));
        stopped.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
            events: vec![VideoRecorderEvent::RawSceneEnded {
                reason: RawSceneEndReason::Stopped,
            }],
            snapshot: None,
        }));
        stopped.run(SETTLE_MS);
        let stopped_shot = render_video(rig, &stopped);
        assert!(
            changed_bounds(&before, &stopped_shot).is_none(),
            "стоп человеком баннера не даёт: кадр прежний"
        );
        check_golden("raw_scene_size_limit_banner", &size_limit_shot);
    });
}

#[test]
fn a_scene_that_could_not_start_resets_the_shutter_and_shows_its_banner() {
    with_rig(|rig| {
        let mut driver = driver_with(armed_facts(RecordingState::Idle));
        driver.act(ScreenAction::ShutterTapped { at: driver.now() });
        driver.run(SETTLE_MS);
        assert!(
            driver.screen().state().video().is_start_pending(),
            "старт ушёл рекордеру"
        );
        let id = VideoCommandId::from_raw(1);
        driver.act(ScreenAction::VideoCommandSubmitted {
            kind: VideoCommandKind::StartRecording,
            submission: VideoCommandSubmission::Submitted { id },
        });
        driver.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
            events: vec![VideoRecorderEvent::RawSceneEnded {
                reason: RawSceneEndReason::StartFailed,
            }],
            snapshot: None,
        }));
        driver.run(SETTLE_MS);
        assert!(
            !driver.screen().state().video().is_start_pending(),
            "ожидание старта сброшено"
        );
        let shot = render_video(rig, &driver);
        check_golden("raw_scene_start_failed_banner", &shot);
    });
}

#[test]
fn the_debug_page_shows_the_raw_scene_switch_yellow_when_on() {
    with_rig(|rig| {
        let open_debug = |switch: RawSceneSwitch| {
            let mut driver = driver_with_page(|settings| {
                // «Pause Preview» по умолчанию включён (жёлтый): здесь считается только переключатель «RAW Scene».
                settings.debug.pause_preview = settings_contract::PausePreviewSwitch::Off;
                settings.debug.raw_scene = switch;
            });
            driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
            driver.run(SETTLE_MS);
            driver
        };
        let off = open_debug(RawSceneSwitch::Off);
        let on = open_debug(RawSceneSwitch::On);
        let on_shot = crate::render(rig, &on);
        assert_eq!(
            yellow_switch_centers_px(&off).len(),
            0,
            "тумблер выключен — жёлтых переключателей нет"
        );
        assert_eq!(
            yellow_switch_centers_px(&on).len(),
            1,
            "тумблер «RAW Scene» включён — один жёлтый переключатель"
        );
        check_golden("settings_debug_page_raw_scene_on", &on_shot);
    });
}
