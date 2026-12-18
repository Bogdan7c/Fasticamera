//! Верхняя панель VIDEO: кнопка `Dual-Cam` рядом с плашкой формата (решение владельца 09.12.2026) и вид
//! «запись запускается» капсулы таймера.
//!
//! * Кнопка `Dual-Cam` видна в покое режима VIDEO, не принимает касаний во время записи и ведёт в тот же
//!   обработчик, что и пункт `Dual-Cam` меню инструментов: один путь включения, одинаковые эффекты.
//! * Пока рекордер не подтвердил старт (`VideoScreenState::is_start_pending`), капсула таймера уже на месте, но
//!   красный приглушён и таймер стоит; с подтверждением (`Accepted`) капсула становится насыщенно-красной.

use shell_contract::haptics::HapticPattern;
use ui_core::geometry::Point;
use ui_draw::color::DisplayColor;
use ui_draw::draw_list::{DrawItem, DrawList};
use ui_draw::icons::IconId;
use ui_draw::shape::ShapeGeometry;
use ui_kit::tokens::UiKitTokens;
use video_contract::DualCamToggle;

use super::test_rig::{Rig, icons_of, ms};
use super::touch_map_test_support::TouchMap;
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::reduce::reduce;
use crate::tools::{ToolId, ToolOption};
use crate::video::{
    VideoCommandId, VideoCommandKind, VideoCommandOutcome, VideoCommandSubmission, VideoRecorderEvent,
    VideoRecorderUpdate,
};

const PHOTO_ROOT: &str = "photo_root";
const DUAL_CAM_BUTTON: &str = "video_dual_cam_button";

fn video_rig() -> Rig {
    let mut rig = Rig::new();
    rig.act(ScreenAction::ModeSelected(CaptureMode::Video));
    rig.run(450);
    rig.effects();
    rig
}

/// Живая (принимающая касания) зона кнопки, если она есть.
fn live_dual_cam_center(rig: &Rig) -> Option<Point> {
    let scene = rig.screen.scene_for_tests().expect("сцена построена");
    TouchMap::of_subtree(scene, PHOTO_ROOT)
        .live()
        .iter()
        .find(|area| area.label == DUAL_CAM_BUTTON && !area.pass_through)
        .and_then(|area| area.effective)
        .map(|rect| rect.center())
}

/// Эффекты переключения режима (без хаптики и прочих побочных: их сравниваем между входами).
fn dual_cam_effects(effects: &[Effect]) -> Vec<Effect> {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Settings(_) | Effect::UpdateDualCamRender(_)))
        .cloned()
        .collect()
}

#[test]
fn dual_cam_button_is_visible_in_video_idle_and_its_tap_turns_dual_cam_on() {
    let mut rig = video_rig();
    let center = live_dual_cam_center(&rig).expect("кнопка Dual-Cam принимает касания в покое VIDEO");
    assert_eq!(
        icons_of(&rig.last, IconId::DualCam).len(),
        1,
        "значок Dual-Cam нарисован один раз"
    );

    rig.tap(center);
    let effects = rig.effects();
    assert!(rig.screen.state().pip().enabled(), "тап включил Dual-Cam");
    assert!(effects.contains(&Effect::Settings(
        settings_contract::SettingChange::VideoDualCamEnabled(DualCamToggle::On)
    )));
    rig.run(300);
    // Включённый режим не дублирует значок справа: состояние показывает сама кнопка.
    assert_eq!(icons_of(&rig.last, IconId::DualCam).len(), 1);

    // Повторный тап выключает.
    let center = live_dual_cam_center(&rig).expect("кнопка на месте");
    rig.tap(center);
    assert!(!rig.screen.state().pip().enabled());
}

#[test]
fn dual_cam_button_takes_no_touch_while_recording_and_the_action_is_rejected() {
    let mut rig = video_rig();
    rig.act(ScreenAction::ShutterTapped { at: ms(rig.now_ms) });
    rig.run(450);
    assert!(rig.screen.state().shutter().is_video_active());
    assert_eq!(
        live_dual_cam_center(&rig),
        None,
        "в записи кнопки нет среди живых зон касания"
    );
    assert!(
        icons_of(&rig.last, IconId::DualCam).is_empty(),
        "в записи кнопка не рисуется"
    );

    let config = rig.screen.config.clone();
    let rejected = reduce(
        rig.screen.state(),
        ScreenAction::DualCamToggled(DualCamToggle::On),
        &config,
    );
    assert_eq!(
        rejected.outcome,
        ActionOutcome::Rejected(Rejection::RecordingInProgress)
    );
    assert!(!rejected.state.pip().enabled(), "режим не переключился");
    assert!(dual_cam_effects(&rejected.effects).is_empty());
    assert!(!rejected.effects.contains(&Effect::Haptic(HapticPattern::SelectionTick)));
}

#[test]
fn dual_cam_button_and_tools_menu_option_produce_the_same_effects() {
    let mut by_button = video_rig();
    let center = live_dual_cam_center(&by_button).expect("кнопка видна");
    by_button.tap(center);
    let button_effects = dual_cam_effects(&by_button.effects());

    let mut by_menu = video_rig();
    by_menu.act(ScreenAction::ControlsMenuOpenRequested);
    by_menu.run(700);
    by_menu.act(ScreenAction::ControlsItemSelected(ToolId::DualCam));
    by_menu.run(300);
    by_menu.effects();
    by_menu.act(ScreenAction::SubmenuOptionSelected(ToolOption::DualCam(
        DualCamToggle::On,
    )));
    let menu_effects = dual_cam_effects(&by_menu.effects());

    assert!(!button_effects.is_empty());
    assert_eq!(button_effects, menu_effects, "один путь включения: одинаковые эффекты");
    assert_eq!(
        by_button.screen.state().pip().enabled(),
        by_menu.screen.state().pip().enabled()
    );
}

/// Заливки широких скруглённых капсул цвета записи (по RGB, альфа — отдельно): это капсула таймера
/// (квадрат затвора — тоже красный скруглённый прямоугольник, но не широкий).
fn record_red_capsule_alphas(list: &DrawList) -> Vec<f32> {
    let red = UiKitTokens::default().colors.record_red;
    let same_rgb = |color: DisplayColor| {
        (color.r - red.r).abs() < 0.01 && (color.g - red.g).abs() < 0.01 && (color.b - red.b).abs() < 0.01
    };
    list.leaf_items()
        .filter_map(|item| match item {
            DrawItem::Shape(shape) => match shape.geometry {
                ShapeGeometry::RoundedRect { size, .. } if size.width > size.height * 2.0 && same_rgb(shape.fill) => {
                    Some(shape.fill.a)
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Прозрачность красного квадрата «Стоп» затвора (не широкая красная фигура).
fn stop_square_opacities(list: &DrawList) -> Vec<f32> {
    let red = UiKitTokens::default().colors.record_red;
    let same_rgb = |color: DisplayColor| {
        (color.r - red.r).abs() < 0.01 && (color.g - red.g).abs() < 0.01 && (color.b - red.b).abs() < 0.01
    };
    list.leaf_items()
        .filter_map(|item| match item {
            DrawItem::Shape(shape) => match shape.geometry {
                ShapeGeometry::RoundedRect { size, .. } if size.width <= size.height * 1.5 && same_rgb(shape.fill) => {
                    Some(shape.opacity.get())
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn timer_capsule_is_dimmed_until_the_recorder_accepts_the_start() {
    let mut rig = Rig::new();
    rig.act(ScreenAction::ModeSelected(CaptureMode::Video));
    rig.run(450);
    rig.act(ScreenAction::ShutterTapped { at: ms(rig.now_ms) });
    let start_id = VideoCommandId::from_raw(1);
    rig.act(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Submitted { id: start_id },
    });
    rig.run(300);
    assert!(rig.screen.state().video().is_start_pending());
    let starting = record_red_capsule_alphas(&rig.last);
    assert_eq!(starting.len(), 1, "одна капсула таймера: {starting:?}");
    assert!(
        starting[0] < 0.6,
        "пока старт не подтверждён, красный приглушён: {starting:?}"
    );
    let square_starting = stop_square_opacities(&rig.last);
    assert_eq!(square_starting.len(), 1, "{square_starting:?}");
    assert!(
        square_starting[0] < 0.9,
        "квадрат «Стоп» приглушён до подтверждения: {square_starting:?}"
    );

    rig.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id: start_id,
            kind: VideoCommandKind::StartRecording,
            outcome: VideoCommandOutcome::Accepted,
        }],
        snapshot: None,
    }));
    rig.run(300);
    assert!(!rig.screen.state().video().is_start_pending());
    let recording = record_red_capsule_alphas(&rig.last);
    assert_eq!(recording.len(), 1, "{recording:?}");
    assert!(
        recording[0] > 0.99,
        "с подтверждением — насыщенный красный записи: {recording:?}"
    );
    let square_recording = stop_square_opacities(&rig.last);
    assert_eq!(square_recording.len(), 1, "{square_recording:?}");
    assert!(
        square_recording[0] > 0.99,
        "с подтверждением квадрат «Стоп» в полную силу: {square_recording:?}"
    );
}

// Верхняя панель и кнопка снимка при RAW-сцене (`sim-04`): отдельным файлом, а не в `screen/mod.rs`, который у предела.
#[path = "screen_raw_scene_tests.rs"]
mod screen_raw_scene_tests;
