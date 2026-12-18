//! Интеграционные тесты виджетов, карты касаний `TouchMap`, безопасных отступов и материалов
//! режима `VIDEO` и `QuickTake` на полном [`CameraScreen`] (сессия 10).

use std::num::NonZeroU64;

use camera_contract::control::{Control, ExposureTime, Iso};
use camera_contract::ids::LensRole;
use shell_contract::edge_insets::RawEdgeInsetsPx;
use shell_contract::haptics::HapticPattern;
use shell_contract::safe_area::SafeAreaInsets;
use shell_contract::touch::TouchPhase;
use ui_core::geometry::Point;
use ui_core::time::MotionPreference;
use ui_draw::draw_list::{DrawItem, DrawList};
use ui_draw::icons::IconId;
use ui_kit::tokens::TextRoleKind;
use video_contract::{
    AssistantOverlayToggle, RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability,
    VideoAssistantFlags, VideoColorProfile, VideoStopReason, ViewAssistMode, ZebraThresholdIre,
};

use super::test_rig::{FRAME_MS, PX_PER_PT, Rig, icons_of, ms, text_count_of};
use super::touch_map_test_support::{TouchMap, describe_conflicts};
use crate::action::ScreenAction;
use crate::effect::{Effect, VideoRecordingKind, VideoScreenIntent};
use crate::facts::CameraFacts;
use crate::manual_exposure_facts::{ManualExposureFacts, ManualExposureRanges, ManualExposureSupport};
use crate::modes::CaptureMode;
use crate::shutter::ShutterState;
use crate::state::PanelState;
use crate::test_support::{settings_facts, zoom_facts};
use crate::video::{QuickTakePhase, VideoFacts};

const PHOTO_ROOT: &str = "photo_root";
const MIN_TARGET_PT: f64 = 44.0;

fn shutter_ns(ns: u64) -> ExposureTime {
    ExposureTime::from_nonzero_nanos(NonZeroU64::new(ns).expect("ненулевая выдержка"))
}

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ненулевой ISO")
}

fn video_facts(recording_state: RecordingState) -> VideoFacts {
    VideoFacts {
        recording_state,
        recorded_duration_us: 12_000_000,
        storage: Some(crate::video::CheckedStorage {
            destination: video_contract::StorageDestination::DefaultMediaStore,
            availability: StorageAvailability::Ready {
                free_bytes: 20 * 1024 * 1024 * 1024,
                total_bytes: 64 * 1024 * 1024 * 1024,
                label: "Internal".into(),
                is_removable_usb: false,
            },
        }),
        space_estimate: Some(RecordingSpaceEstimate {
            free_bytes: 20 * 1024 * 1024 * 1024,
            reserve_bytes: 1024 * 1024 * 1024,
            total_bitrate_bps: 50_000_000,
            remaining_seconds: 2520,
            status: SpaceStatus::Ok,
        }),
        video_still_in_flight: false,
        assistant_overlays: VideoAssistantFlags::default(),
        active_torch: None,
        ..VideoFacts::default()
    }
}

fn manual_supported_facts() -> CameraFacts {
    CameraFacts {
        manual_exposure: ManualExposureFacts {
            shutter_control: Control::Auto,
            iso_control: Control::Auto,
            live_shutter: Some(shutter_ns(16_666_667)),
            live_iso: Some(iso(200)),
            support: ManualExposureSupport::Supported(ManualExposureRanges {
                min_shutter: shutter_ns(100_000),
                max_shutter: shutter_ns(1_000_000_000),
                min_iso: iso(100),
                max_iso: iso(6400),
            }),
        },
        ..zoom_facts(LensRole::Wide)
    }
}

fn video_rig() -> Rig {
    let mut rig = Rig::with_zoom(LensRole::Wide, MotionPreference::Full);
    rig.act(ScreenAction::CameraFactsChanged(manual_supported_facts()));
    rig.act(ScreenAction::ModeSelected(CaptureMode::Video));
    rig.act(ScreenAction::VideoFactsChanged(video_facts(RecordingState::Idle)));
    rig.run(450);
    rig.effects();
    rig
}

fn assert_clean_touch_map(rig: &Rig, context: &str, required_labels: &[&str]) {
    let scene = rig.screen.scene_for_tests().expect("сцена построена");
    let map = TouchMap::of_subtree(scene, PHOTO_ROOT);
    let conflicts: Vec<_> = map
        .conflicts()
        .into_iter()
        .filter(|conflict| !(conflict.area == "zoom_button" && conflict.caught_by == Some("zoom_button")))
        .collect();
    assert!(
        conflicts.is_empty(),
        "{context}: пересечения зон касания:\n{}",
        describe_conflicts(&conflicts)
    );
    assert!(
        map.cut_expansions().is_empty(),
        "{context}: расширенные зоны касания не должны резаться предками"
    );

    for label in required_labels {
        let areas: Vec<_> = map
            .live()
            .iter()
            .filter(|area| area.label == *label && !area.pass_through)
            .collect();
        assert!(!areas.is_empty(), "{context}: живой элемент `{label}` не найден");
        for area in areas {
            let effective = area.effective.expect("у живого элемента есть действующая область");
            assert!(
                effective.size.width + 1e-6 >= MIN_TARGET_PT && effective.size.height + 1e-6 >= MIN_TARGET_PT,
                "{context}: элемент `{label}` слишком мал для пальца ({}×{} pt < {MIN_TARGET_PT} pt)",
                effective.size.width,
                effective.size.height
            );
        }
    }
}

fn live_center_for(rig: &Rig, label: &str) -> Point {
    let scene = rig.screen.scene_for_tests().expect("сцена построена");
    TouchMap::of_subtree(scene, PHOTO_ROOT)
        .live()
        .iter()
        .find(|area| area.label == label && !area.pass_through)
        .and_then(|area| area.effective)
        .expect(label)
        .center()
}

fn count_backdrop_blur_groups(list: &DrawList) -> usize {
    list.leaf_items()
        .filter(|item| matches!(item, DrawItem::Glass(_)))
        .count()
}

#[test]
fn video_recording_shutter_row_has_5_non_overlapping_targets_and_zero_blur_glass() {
    let mut rig = video_rig();
    assert_eq!(
        count_backdrop_blur_groups(&rig.last),
        0,
        "в покое VIDEO 0 размытых групп стекла"
    );
    assert_clean_touch_map(
        &rig,
        "VIDEO покой",
        &[
            "video_format_pill",
            "shutter",
            "white_button",
            "manual_exposure_button",
            "flip_button",
        ],
    );

    // Старт записи: все 5 контролов линии затвора + Flip видны, >= 44 pt, без наложений, 0 blur glass.
    rig.act(ScreenAction::ShutterTapped { at: ms(rig.now_ms) });
    rig.run(450);
    assert!(rig.screen.state().shutter().is_video_active());
    assert_eq!(
        count_backdrop_blur_groups(&rig.last),
        0,
        "во время записи VIDEO 0 размытых групп стекла"
    );
    assert_clean_touch_map(
        &rig,
        "VIDEO активная запись",
        &[
            "video_pause_button",
            "white_button",
            "shutter",
            "manual_exposure_button",
            "video_photo_button",
            "flip_button",
        ],
    );

    // Пауза → Resume через настоящие тапы по узлам TouchMap.
    let pause_pt = live_center_for(&rig, "video_pause_button");
    rig.tap(pause_pt);
    assert!(matches!(rig.screen.state().shutter(), ShutterState::Paused { .. }));
    assert!(
        rig.effects()
            .contains(&Effect::Video(VideoScreenIntent::PauseRecording))
    );
    assert_eq!(icons_of(&rig.last, IconId::Play).len(), 1);

    let photo_pt = live_center_for(&rig, "video_photo_button");
    rig.tap(photo_pt);
    assert!(
        rig.effects()
            .contains(&Effect::Video(VideoScreenIntent::CaptureVideoStill)),
        "боковая кнопка Photo во время записи снимает видеофото"
    );
}

#[test]
fn format_popover_manual_presets_and_dual_cam_pip_are_tappable_without_conflicts() {
    let mut rig = video_rig();
    rig.act(settings_facts(|s| {
        s.video.color = VideoColorProfile::LogAcescct;
        s.video.view_assist = ViewAssistMode::FlatLog;
    }));
    rig.run(200);

    // Нажатие на верхнюю плашку открывает поповер формата.
    let pill = live_center_for(&rig, "video_format_pill");
    rig.tap(pill);
    rig.run(400);
    assert_eq!(rig.screen.state().panel, PanelState::VideoFormatPopover);
    assert_eq!(
        count_backdrop_blur_groups(&rig.last),
        0,
        "в поповере формата 0 размытых групп стекла"
    );
    assert_clean_touch_map(&rig, "VIDEO поповер формата", &["video_popover_option"]);

    // Выбор ручной карточки с 4 чипами выдержки (закрываем поповер тапом мимо по кадру).
    rig.tap(rig.frame_center());
    rig.run(400);
    assert_eq!(rig.screen.state().panel, PanelState::Closed);

    let manual_btn = live_center_for(&rig, "manual_exposure_button");
    rig.tap(manual_btn);
    rig.run(450);
    assert_eq!(
        count_backdrop_blur_groups(&rig.last),
        0,
        "в карточке выдержки с пресетами 0 размытых групп стекла"
    );
    assert_clean_touch_map(
        &rig,
        "VIDEO ручная карточка с пресетами",
        &["manual_shutter_preset", "manual_exposure_button"],
    );

    // Dual-Cam PiP: включаем, проверяем, что окно PiP в TouchMap не спорит с низом и панелями.
    rig.tap(manual_btn);
    rig.run(450);
    rig.act(ScreenAction::DualCamToggled(video_contract::DualCamToggle::On));
    rig.run(300);
    assert!(rig.screen.state().pip().enabled());
    assert_eq!(
        count_backdrop_blur_groups(&rig.last),
        0,
        "Dual-Cam PiP не использует размытое стекло"
    );
    assert_clean_touch_map(
        &rig,
        "VIDEO Dual-Cam PiP",
        &["video_format_pill", "shutter", "dual_cam_pip_overlay"],
    );
}

#[test]
fn safe_area_top_clamps_video_pill_timer_and_popover() {
    let mut rig = video_rig();
    let top_px: i32 = 156;
    let safe = SafeAreaInsets::try_from_insets(RawEdgeInsetsPx {
        left: 0,
        top: top_px,
        right: 0,
        bottom: 60,
    })
    .expect("безопасные отступы");
    rig.act(ScreenAction::SafeAreaChanged(safe));
    rig.run(450);

    let top_pt = f64::from(top_px) / f64::from(PX_PER_PT);
    let min_allowed_top = top_pt + rig.screen.config.widgets.video.safe_top_margin_pt - 1e-6;
    {
        let scene = rig.screen.scene_for_tests().expect("сцена построена");
        let map = TouchMap::of_subtree(scene, PHOTO_ROOT);
        for area in map.live().iter().filter(|area| area.label == "video_format_pill") {
            let rect = area.effective.expect("действующая область");
            assert!(
                rect.min_y() >= min_allowed_top,
                "video_format_pill вылез выше safe_top_pt + margin: min_y={} < {min_allowed_top}",
                rect.min_y()
            );
        }
    }

    rig.act(ScreenAction::VideoFormatPillTapped);
    rig.run(450);
    let scene = rig.screen.scene_for_tests().expect("сцена построена");
    let map = TouchMap::of_subtree(scene, PHOTO_ROOT);
    for area in map.live().iter().filter(|area| area.label == "video_popover_option") {
        let rect = area.effective.expect("действующая область");
        assert!(
            rect.min_y() >= min_allowed_top,
            "video_popover_option вылез выше safe_top_pt + margin: min_y={} < {min_allowed_top}",
            rect.min_y()
        );
    }

    // Во время записи проверяем прижим таймера 00:00:00.
    rig.act(ScreenAction::ShutterTapped { at: ms(rig.now_ms) });
    rig.run(300);
    let geometry = rig.point_with(|g| {
        let safe_top = g.safe_top_pt(rig.screen.state().safe_area());
        g.config()
            .video
            .recording_timer_rect(g.screen().size.width, g.bottom_shift_pt(), safe_top)
            .origin
    });
    assert!(
        geometry.y >= min_allowed_top,
        "таймер записи вылез выше safe_top_pt + margin: y={} < {min_allowed_top}",
        geometry.y
    );
}

#[test]
fn quicktake_real_touch_hold_and_drag_to_lock_and_va6_independent_slot() {
    let mut rig = Rig::new();
    rig.act(ScreenAction::VideoFactsChanged(video_facts(RecordingState::Idle)));
    rig.run(400);
    rig.effects();

    let shutter = rig.shutter_center();
    let start = rig.now_ms;
    // Удерживаем палец 420 мс -> старт QuickTake.
    rig.touch(TouchPhase::Began, shutter, start);
    rig.now_ms = start + 420;
    rig.frame();
    assert!(matches!(
        rig.screen.state().video().quicktake(),
        QuickTakePhase::HoldingTouch { .. }
    ));
    let began_effects = rig.effects();
    assert!(began_effects.contains(&Effect::Video(VideoScreenIntent::StartRecording(
        VideoRecordingKind::QuickTake
    ))));

    // Протягиваем вправо на 100% длины трека -> замок и RigidImpact.
    let lock_dx = rig.screen.config.widgets.video.quicktake_track_length_pt;
    let locked_pt = Point::new(shutter.x + lock_dx, shutter.y);
    for step in 1..=6 {
        let t = step as f64 / 6.0;
        let pt = Point::new(shutter.x + lock_dx * t, shutter.y);
        rig.now_ms += FRAME_MS;
        rig.touch(TouchPhase::Moved, pt, rig.now_ms);
        rig.frame();
    }
    rig.now_ms += FRAME_MS;
    rig.touch(TouchPhase::Ended, locked_pt, rig.now_ms);
    rig.frame();

    assert!(matches!(
        rig.screen.state().video().quicktake(),
        QuickTakePhase::Locked { .. }
    ));
    assert!(matches!(
        rig.screen.state().shutter(),
        ShutterState::RecordingLocked { .. }
    ));
    let drag_effects = rig.effects();
    assert!(drag_effects.contains(&Effect::Haptic(HapticPattern::RigidImpact)));
    assert!(
        !drag_effects
            .iter()
            .any(|e| matches!(e, Effect::Video(VideoScreenIntent::StopRecording(_)))),
        "отпускание пальца после замка не останавливает запись"
    );

    // VA6 индикатор появляется во время видеозаписи (и в режиме VIDEO) независимо от View Assist.
    rig.act(ScreenAction::VideoAssistantOverlaysChanged(VideoAssistantFlags {
        manual_focus_overlay: AssistantOverlayToggle::On,
        zebra_ire: Some(ZebraThresholdIre::try_from(95u8).expect("95 IRE")),
        focus_peaking: AssistantOverlayToggle::Off,
    }));
    rig.run(100);
    assert_eq!(text_count_of(&rig.last, "MF · ZEBRA 95", TextRoleKind::Caption), 1);

    // Повторный тап по затвору останавливает QuickTake.
    rig.tap(shutter);
    assert_eq!(rig.screen.state().shutter(), ShutterState::Idle);
    assert!(rig.effects().contains(&Effect::Video(VideoScreenIntent::StopRecording(
        VideoStopReason::UserStopped
    ))));
}
