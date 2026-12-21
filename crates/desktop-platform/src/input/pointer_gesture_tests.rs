//! Мышь проверяется НАСТОЯЩИМИ распознавателями жестов экрана (`ui-core`): касания, которые выдаёт переводчик мыши,
//! подаются в `GestureArena` с распознавателями щипка и перетаскивания, как у экрана камеры. Так тест доказывает,
//! что щипок мышью экран получает именно как щипок двумя пальцами (FR115, FR116), а не «касания вообще».

use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::SurfaceSize;
use shell_contract::touch::{SurfacePoint, TouchSample};
use ui_core::geometry::{Insets, Size};
use ui_core::gesture::{GestureArena, GestureConfig, GestureData, GestureState, PanSpec, PinchSpec, RecognizerSpec};
use ui_core::input::{PointScale, PointScaleRule, PointerSample};
use ui_core::tree::UiTree;

use super::pointer::{ButtonState, PointerInput, PointerTranslator};
use crate::window_fit::{CursorMapping, CursorPlacement};

/// Экран телефона владельца.
const SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};

/// Что распознала арена: метка распознавателя, состояние и масштаб щипка (если это щипок).
#[derive(Debug, Clone)]
struct Recognized {
    intent: &'static str,
    state: GestureState,
    pinch_scale: Option<f64>,
}

fn at(millis: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(millis * 1_000_000)
}

fn moved(x_px: f32, y_px: f32) -> PointerInput {
    PointerInput::Moved(CursorMapping {
        point: SurfacePoint { x_px, y_px },
        placement: CursorPlacement::Inside,
    })
}

/// Мышь → касания → арена со щипком и перетаскиванием на весь экран; всё, что распознано.
fn recognize(inputs: &[(PointerInput, i64)], idle_until_ms: i64) -> Vec<Recognized> {
    let mut arena = GestureArena::new(GestureConfig::default()).expect("конфиг арены");
    let tree = UiTree::new(Size::new(440.0, 982.0), Insets::ZERO).expect("дерево");
    let node = tree.root();
    arena
        .add_recognizer(node, RecognizerSpec::Pinch(PinchSpec::default()), "pinch")
        .expect("щипок");
    arena
        .add_recognizer(node, RecognizerSpec::Pan(PanSpec::default()), "pan")
        .expect("перетаскивание");
    let scale = PointScale::for_surface_width(PointScaleRule::default(), SURFACE.width_px).expect("масштаб");
    let mut translator = PointerTranslator::new(SURFACE);
    let mut recognized = Vec::new();
    let mut feed = |touches: Vec<TouchSample>, arena: &mut GestureArena<&'static str>| {
        for touch in touches {
            let _disposition = arena.handle_pointer(PointerSample::from_touch(&touch, scale), &[node]);
            let _advance = arena.advance_time(touch.time);
            recognized.extend(arena.drain_events().into_iter().map(|event| Recognized {
                intent: event.intent,
                state: event.state,
                pinch_scale: match event.data {
                    GestureData::Pinch { scale, .. } => Some(scale),
                    _ => None,
                },
            }));
        }
    };
    for (input, millis) in inputs {
        feed(translator.handle(*input, at(*millis)), &mut arena);
    }
    // Кадр окна после простоя закрывает щипок колесом.
    feed(translator.on_frame(at(idle_until_ms)), &mut arena);
    recognized
}

fn largest_pinch(recognized: &[Recognized]) -> Option<f64> {
    recognized
        .iter()
        .filter_map(|event| event.pinch_scale)
        .fold(None, |largest: Option<f64>, scale| {
            Some(largest.map_or(scale, |seen| seen.max(scale)))
        })
}

#[test]
fn wheel_up_is_recognized_by_the_screen_pinch_recognizer_as_a_growing_pinch() {
    let mut inputs = vec![(moved(540.0, 1200.0), 0)];
    for step in 0..6 {
        inputs.push((PointerInput::Wheel { lines: 1.0 }, 10 + step * 16));
    }
    let recognized = recognize(&inputs, 2_000);
    let scale = largest_pinch(&recognized).unwrap_or_else(|| panic!("щипок не распознан: {recognized:?}"));
    assert!(scale > 1.2, "колесо вверх разводит пальцы: масштаб {scale}");
    // Каждый щелчок колеса — шаг разведения: масштаб щипка только растёт (без рывков назад).
    let scales: Vec<f64> = recognized.iter().filter_map(|event| event.pinch_scale).collect();
    assert!(
        scales.windows(2).all(|pair| pair[1] >= pair[0]),
        "масштаб щипка колесом вверх не должен убывать: {scales:?}"
    );
    // Перетаскивание при щипке колесом не начинается: его распознаватель сдаётся (`Failed`), как только два
    // пальца пошли в стороны. Сдача — нормальный исход арены, а начатое перетаскивание сдвинуло бы экран.
    assert!(
        recognized
            .iter()
            .filter(|event| event.intent == "pan")
            .all(|event| matches!(event.state, GestureState::Failed | GestureState::Cancelled)),
        "колесо не начинает перетаскивание: {recognized:?}"
    );
}

#[test]
fn wheel_down_shrinks_the_pinch() {
    let mut inputs = vec![(moved(540.0, 1200.0), 0)];
    for step in 0..4 {
        inputs.push((PointerInput::Wheel { lines: -1.0 }, 10 + step * 16));
    }
    let recognized = recognize(&inputs, 2_000);
    let smallest = recognized
        .iter()
        .filter_map(|event| event.pinch_scale)
        .fold(f64::INFINITY, f64::min);
    assert!(smallest < 0.9, "колесо вниз сводит пальцы: {recognized:?}");
}

#[test]
fn ctrl_drag_is_a_pinch_and_plain_drag_is_a_pan() {
    let pinch = recognize(
        &[
            (moved(500.0, 900.0), 0),
            (PointerInput::Ctrl(ButtonState::Pressed), 1),
            (PointerInput::LeftButton(ButtonState::Pressed), 2),
            (moved(580.0, 900.0), 18),
            (moved(700.0, 900.0), 34),
            (moved(800.0, 900.0), 50),
            (PointerInput::LeftButton(ButtonState::Released), 66),
        ],
        2_000,
    );
    let scale = largest_pinch(&pinch).unwrap_or_else(|| panic!("Ctrl+перетаскивание не щипок: {pinch:?}"));
    assert!(scale > 1.0, "вправо — развести: {scale}");

    let pan = recognize(
        &[
            (moved(500.0, 900.0), 0),
            (PointerInput::LeftButton(ButtonState::Pressed), 2),
            (moved(560.0, 900.0), 18),
            (moved(700.0, 900.0), 34),
            (PointerInput::LeftButton(ButtonState::Released), 50),
        ],
        2_000,
    );
    assert!(pan.iter().any(|event| event.intent == "pan"), "{pan:?}");
    assert!(
        pan.iter().all(|event| event.pinch_scale.is_none()),
        "один палец — не щипок"
    );
}
