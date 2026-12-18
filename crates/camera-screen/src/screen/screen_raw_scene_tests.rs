//! RAW-сцена на живом экране (`sim-04`, FR85, FR90): что человек видит в верхней панели видео в каждом состоянии
//! и пропадает ли кнопка снимка. Настоящие кадры → список рисования и карта касаний.

use settings_contract::{FlightRecorderSwitch, RawSceneSwitch};
use ui_draw::color::DisplayColor;
use ui_draw::draw_list::{DrawItem, DrawList};
use ui_draw::shape::ShapeGeometry;
use ui_kit::tokens::{TextRoleKind, UiKitTokens};
use video_contract::RecordingState;

use crate::action::ScreenAction;
use crate::modes::CaptureMode;
use crate::screen::test_rig::{Rig, ms, text_count_of};
use crate::screen::touch_map_test_support::TouchMap;
use crate::video::{
    RawSceneFacts, RawScenePhase, RawSceneReadiness, VideoCommandId, VideoCommandKind, VideoCommandOutcome,
    VideoCommandSubmission, VideoFacts, VideoRecorderEvent, VideoRecorderUpdate,
};

const PHOTO_ROOT: &str = "photo_root";
const USEFUL_CAPACITY_US: u64 = 16_000_000;

fn armed() -> RawSceneReadiness {
    RawSceneReadiness::Armed {
        useful_capacity_us: USEFUL_CAPACITY_US,
    }
}

/// Экран в режиме ВИДЕО в покое, кнопка записи взведена (или нет) на сцену.
fn video_rig(readiness: RawSceneReadiness) -> Rig {
    let mut rig = Rig::new();
    rig.act(ScreenAction::ModeSelected(CaptureMode::Video));
    rig.act(ScreenAction::VideoFactsChanged(VideoFacts {
        raw_scene_readiness: readiness,
        ..VideoFacts::default()
    }));
    rig.run(450);
    rig.effects();
    rig
}

/// Нажатие записи и подтверждение старта службой (как на телефоне: сначала затвор, потом факты).
fn press_record_and_accept(rig: &mut Rig) {
    rig.act(ScreenAction::ShutterTapped { at: ms(rig.now_ms) });
    rig.act(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Submitted {
            id: VideoCommandId::from_raw(1),
        },
    });
    rig.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id: VideoCommandId::from_raw(1),
            kind: VideoCommandKind::StartRecording,
            outcome: VideoCommandOutcome::Accepted,
        }],
        snapshot: None,
    }));
}

/// Факты идущей сцены службы.
fn scene_facts(phase: RawScenePhase, useful_remaining_us: u64) -> ScreenAction {
    ScreenAction::VideoFactsChanged(VideoFacts {
        recording_state: RecordingState::Recording,
        raw_scene_readiness: armed(),
        raw_scene: Some(RawSceneFacts {
            phase,
            useful_remaining_us,
        }),
        ..VideoFacts::default()
    })
}

/// Заливки широких скруглённых капсул (плашки и капсула таймера; квадрат затвора не широкий).
fn wide_capsule_fills(list: &DrawList) -> Vec<DisplayColor> {
    list.leaf_items()
        .filter_map(|item| match item {
            DrawItem::Shape(shape) => match shape.geometry {
                ShapeGeometry::RoundedRect { size, .. } if size.width > size.height * 2.0 => Some(shape.fill),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn has_fill(list: &DrawList, wanted: DisplayColor) -> bool {
    wide_capsule_fills(list).iter().any(|fill| {
        (fill.r - wanted.r).abs() < 0.01
            && (fill.g - wanted.g).abs() < 0.01
            && (fill.b - wanted.b).abs() < 0.01
            && fill.a > 0.99
    })
}

/// Принимает ли касания узел `label` (живая зона в карте касаний).
fn is_live(rig: &Rig, label: &str) -> bool {
    let scene = rig.screen.scene_for_tests().expect("сцена построена");
    TouchMap::of_subtree(scene, PHOTO_ROOT)
        .live()
        .iter()
        .any(|area| area.label == label && !area.pass_through)
}

fn caption(rig: &Rig, text: &str) -> usize {
    text_count_of(&rig.last, text, TextRoleKind::Caption)
}

#[test]
fn an_armed_button_shows_the_scene_capacity_instead_of_the_format_and_a_plain_one_keeps_the_format() {
    let plain = video_rig(RawSceneReadiness::NotArmed);
    let format_label = plain.screen.state().effective_video_summary().format_label;
    assert_eq!(
        caption(&plain, &format_label),
        1,
        "обычное видео: подпись формата как была"
    );
    assert_eq!(caption(&plain, "RAW · 16 s"), 0);

    let armed_rig = video_rig(armed());
    assert_eq!(
        caption(&armed_rig, "RAW · 16 s"),
        1,
        "кнопка снимет сцену: ёмкость в секундах"
    );
    assert_eq!(
        caption(&armed_rig, &format_label),
        0,
        "подпись формата на её месте не показывается"
    );
}

#[test]
fn between_the_press_and_the_first_scene_facts_the_capsule_says_raw_and_not_a_video_timer() {
    let mut rig = video_rig(armed());

    rig.act(ScreenAction::ShutterTapped { at: ms(rig.now_ms) });
    rig.run(100);

    assert!(rig.screen.state().shutter().is_video_active());
    assert_eq!(caption(&rig, "RAW"), 1, "капсула «RAW» до подтверждения старта");
    assert_eq!(caption(&rig, "00:00:00"), 0, "таймера видео нет");
    assert!(
        !is_live(&rig, "video_photo_button"),
        "кнопка снимка не мигает до первых фактов сцены"
    );
    assert!(
        !is_live(&rig, "video_pause_button"),
        "кнопка паузы тоже не мигает до первых фактов сцены"
    );
}

#[test]
fn the_warm_up_is_a_yellow_capsule_counting_down_in_tenths() {
    let mut rig = video_rig(armed());
    press_record_and_accept(&mut rig);

    rig.act(scene_facts(
        RawScenePhase::WarmingUp {
            remaining_us: 2_100_000,
        },
        USEFUL_CAPACITY_US,
    ));

    assert_eq!(
        caption(&rig, "WARM-UP 2.1"),
        1,
        "разгон: оставшиеся секунды с десятой долей"
    );
    assert_eq!(caption(&rig, "00:00:00"), 0);
    let tokens = UiKitTokens::default().colors;
    assert!(
        has_fill(&rig.last, tokens.focus_yellow),
        "разгон — заметный не-красный цвет"
    );
    assert!(
        !has_fill(&rig.last, tokens.record_red),
        "красной капсулы записи в разгоне нет"
    );

    // Секунда ходов экрана без новых фактов: подпись идёт по часам экрана, а не ждёт снимка службы.
    rig.run(1_000);
    let ticking: usize = ["WARM-UP 1.0", "WARM-UP 1.1", "WARM-UP 1.2"]
        .iter()
        .map(|text| caption(&rig, text))
        .sum();
    assert_eq!(ticking, 1, "через секунду осталось около 1.1 с");
}

#[test]
fn after_the_warm_up_the_capsule_turns_red_and_shows_the_useful_time_left() {
    let mut rig = video_rig(armed());
    press_record_and_accept(&mut rig);
    rig.act(scene_facts(
        RawScenePhase::WarmingUp { remaining_us: 100_000 },
        USEFUL_CAPACITY_US,
    ));
    assert_eq!(caption(&rig, "WARM-UP 0.1"), 1);

    rig.act(scene_facts(RawScenePhase::Recording, 14_000_000));

    assert_eq!(
        caption(&rig, "RAW 0:14"),
        1,
        "полезная часть: красная капсула с остатком"
    );
    assert_eq!(caption(&rig, "WARM-UP 0.1"), 0);
    let tokens = UiKitTokens::default().colors;
    assert!(has_fill(&rig.last, tokens.record_red), "после разгона капсула красная");
    assert!(!has_fill(&rig.last, tokens.focus_yellow));
}

#[test]
fn the_pause_and_still_photo_buttons_are_hidden_during_a_scene_and_present_in_ordinary_video() {
    let mut scene = video_rig(armed());
    press_record_and_accept(&mut scene);
    scene.act(scene_facts(RawScenePhase::Recording, 10_000_000));
    scene.run(450);
    assert!(
        !is_live(&scene, "video_pause_button"),
        "кнопки паузы во время сцены нет (FR92)"
    );
    assert!(
        !is_live(&scene, "video_photo_button"),
        "кнопки снимка во время сцены нет (FR90)"
    );

    let mut ordinary = video_rig(RawSceneReadiness::NotArmed);
    press_record_and_accept(&mut ordinary);
    ordinary.run(450);
    assert!(
        is_live(&ordinary, "video_pause_button"),
        "в обычном видео кнопка паузы как была"
    );
    assert!(
        is_live(&ordinary, "video_photo_button"),
        "в обычном видео кнопка снимка как была"
    );
}

#[test]
fn the_debug_badge_shows_for_the_journal_or_the_scene_and_hides_when_both_are_off() {
    let combinations = [
        (FlightRecorderSwitch::Off, RawSceneSwitch::Off, 0),
        (FlightRecorderSwitch::On, RawSceneSwitch::Off, 1),
        (FlightRecorderSwitch::Off, RawSceneSwitch::On, 1),
        (FlightRecorderSwitch::On, RawSceneSwitch::On, 1),
    ];
    for (journal, scene, badges) in combinations {
        let mut rig = Rig::new();
        rig.act(crate::test_support::debug_badge_fact(
            settings_contract::DebugSettings {
                flight_recorder: journal,
                raw_scene: scene,
                ..settings_contract::DebugSettings::default()
            },
        ));
        rig.run(100);
        assert_eq!(
            caption(&rig, "Debug"),
            badges,
            "журнал {journal:?}, сцена {scene:?}: значков «Debug»"
        );
    }
}

#[test]
fn the_mode_pill_state_is_restored_after_a_scene_ends_by_the_limit() {
    let mut rig = video_rig(armed());
    press_record_and_accept(&mut rig);
    rig.act(scene_facts(RawScenePhase::Recording, 100_000));

    rig.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::RawSceneEnded {
            reason: crate::video::RawSceneEndReason::SizeLimit,
        }],
        snapshot: None,
    }));
    rig.act(ScreenAction::VideoFactsChanged(VideoFacts {
        raw_scene_readiness: armed(),
        ..VideoFacts::default()
    }));
    rig.run(450);

    assert!(!rig.screen.state().shutter().is_video_active(), "затвор в покое");
    assert_eq!(caption(&rig, "RAW · 16 s"), 1, "в покое снова плашка готовности");
    assert_eq!(caption(&rig, "RAW 0:00"), 0, "капсулы записи нет");
}
