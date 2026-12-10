//! Рамка QuickTake на полном экране: при записи из `PHOTO` вне окна `16:9` плавно появляется затемнение, окно — то
//! самое, которое render выбирает для файла (одна формула `video_contract::file_window_in_photo_frame`).

use shell_contract::touch::TouchPhase;
use ui_draw::color::DisplayColor;
use ui_draw::draw_list::{DrawItem, DrawList};
use ui_draw::shape::ShapeGeometry;
use video_contract::{PhotoFrameShape, RecordingState, VideoSourceFrame, file_window_in_photo_frame};

use super::test_rig::{FRAME_MS, PX_PER_PT, Rig, near};
use crate::action::ScreenAction;
use crate::effect::{Effect, VideoRecordingKind, VideoScreenIntent};
use crate::settings::AspectRatio;
use crate::tools::{ToolId, ToolOption};
use crate::video::{QuickTakePhase, VideoFacts};

/// Затемняющая полоса рамки в пикселях: центр и размер, непрозрачность.
#[derive(Debug, Clone, Copy)]
struct Bar {
    center_x: f32,
    width: f32,
    height: f32,
    opacity: f32,
}

/// Полосы рамки QuickTake в списке рисования: чёрные полупрозрачные прямоугольники высотой в кадр, уже кадра.
/// (Подложка вне кадра непрозрачна, затемнение снимка — на весь кадр: оба под условие не подходят.)
fn bars_in(list: &DrawList, frame_height_px: f32, frame_width_px: f32) -> Vec<Bar> {
    list.leaf_items()
        .filter_map(|item| match item {
            DrawItem::Shape(shape) if shape.fill == DisplayColor::BLACK => match shape.geometry {
                ShapeGeometry::RoundedRect { size, .. }
                    if shape.opacity.get() > 0.0
                        && shape.opacity.get() < 1.0
                        && near(size.height, frame_height_px, 1.0)
                        && size.width < frame_width_px * 0.9 =>
                {
                    Some(Bar {
                        center_x: shape.transform.tx,
                        width: size.width,
                        height: size.height,
                        opacity: shape.opacity.get(),
                    })
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Экран в режиме `PHOTO` с живой камерой и готовым к записи видео, соотношение — `aspect`.
fn photo_rig(aspect: AspectRatio) -> Rig {
    let mut rig = Rig::new();
    rig.act(ScreenAction::VideoFactsChanged(VideoFacts {
        recording_state: RecordingState::Idle,
        ..VideoFacts::default()
    }));
    if aspect != AspectRatio::FourByThree {
        rig.act(ScreenAction::ControlsMenuOpenRequested);
        rig.act(ScreenAction::ControlsItemSelected(ToolId::Aspect));
        rig.act(ScreenAction::SubmenuOptionSelected(ToolOption::Aspect(aspect)));
        rig.act(ScreenAction::ControlsMenuCloseRequested);
    }
    rig.run(900);
    assert_eq!(rig.screen.state().settings().aspect, aspect);
    rig.effects();
    rig
}

/// Размер кадра фото в пикселях `(ширина, высота)`.
fn frame_px(rig: &Rig, aspect: AspectRatio) -> (f32, f32, f32) {
    let layout = rig.screen.state().layout().expect("раскладка");
    let frame = layout.frame_rect(aspect);
    (
        frame.size.width as f32 * PX_PER_PT,
        frame.size.height as f32 * PX_PER_PT,
        frame.min_x() as f32 * PX_PER_PT,
    )
}

/// Удержание затвора до старта QuickTake (как у владельца: палец держат, запись пошла).
fn start_quicktake(rig: &mut Rig) {
    let shutter = rig.shutter_center();
    let start = rig.now_ms;
    rig.touch(TouchPhase::Began, shutter, start);
    rig.now_ms = start + 420;
    rig.frame();
    assert!(matches!(
        rig.screen.state().video().quicktake(),
        QuickTakePhase::HoldingTouch { .. }
    ));
    assert!(rig.effects().contains(&Effect::Video(VideoScreenIntent::StartRecording(
        VideoRecordingKind::QuickTake
    ))));
}

fn peak_alpha(rig: &Rig) -> f32 {
    rig.screen.config.widgets.overlay.quicktake_mask_peak_alpha
}

fn ramp_ms(rig: &Rig) -> i64 {
    rig.screen.config.widgets.overlay.quicktake_mask_ramp_ms as i64
}

#[test]
fn quicktake_from_four_by_three_dims_outside_the_sixteen_by_nine_window_with_a_timed_ramp() {
    let mut rig = photo_rig(AspectRatio::FourByThree);
    let (frame_w, frame_h, frame_left) = frame_px(&rig, AspectRatio::FourByThree);
    assert!(
        bars_in(&rig.last, frame_h, frame_w).is_empty(),
        "до QuickTake затемнения нет"
    );

    start_quicktake(&mut rig);
    let started_at = rig.now_ms;
    let ramp = ramp_ms(&rig);
    let peak = peak_alpha(&rig);
    let mut series: Vec<(i64, f32)> = Vec::new();
    while rig.now_ms < started_at + ramp + 300 {
        rig.now_ms += FRAME_MS;
        let bars = bars_in(rig.frame(), frame_h, frame_w);
        let opacity = bars.first().map_or(0.0, |bar| bar.opacity);
        series.push((rig.now_ms - started_at, opacity));
    }

    // Рампа идёт по времени: к середине — около половины глубины, к концу — ровно глубина из конфига.
    let at = |elapsed: i64| {
        series
            .iter()
            .min_by_key(|(t, _)| (t - elapsed).abs())
            .map(|(_, opacity)| *opacity)
            .expect("серия")
    };
    assert!(
        near(at(ramp / 2), peak / 2.0, peak * 0.15),
        "середина рампы ≈ половина глубины {peak}: {}",
        at(ramp / 2)
    );
    assert!(near(at(ramp + 200), peak, 0.005), "после рампы — полная глубина {peak}");
    assert!(
        series.windows(2).all(|pair| pair[1].1 + 1e-6 >= pair[0].1),
        "рампа без провалов: {series:?}"
    );

    // Полосы: две, по бокам кадра, ширина — по общей формуле; окно между ними — `16:9` (на портрете 9:16).
    let bars = bars_in(&rig.last, frame_h, frame_w);
    assert_eq!(bars.len(), 2, "{bars:?}");
    let window = file_window_in_photo_frame(PhotoFrameShape::FourByThree);
    let expected_bar_w = frame_w * window.start;
    for bar in &bars {
        assert!(
            near(bar.width, expected_bar_w, 1.5),
            "ширина полосы {bar:?} ≈ {expected_bar_w}"
        );
        assert!(near(bar.height, frame_h, 1.0));
    }
    let left = bars.iter().map(|bar| bar.center_x).fold(f32::MAX, f32::min);
    let right = bars.iter().map(|bar| bar.center_x).fold(f32::MIN, f32::max);
    assert!(
        near(left, frame_left + expected_bar_w / 2.0, 1.5),
        "левая полоса у левого края"
    );
    assert!(
        near(right, frame_left + frame_w - expected_bar_w / 2.0, 1.5),
        "правая полоса у правого края"
    );
    let window_w = frame_w - 2.0 * expected_bar_w;
    assert!(
        near(window_w / frame_h, 9.0 / 16.0, 0.005),
        "окно между полосами — кадр 16:9 в портрете: {}",
        window_w / frame_h
    );
}

#[test]
fn the_mask_fades_out_when_the_quicktake_recording_stops() {
    let mut rig = photo_rig(AspectRatio::FourByThree);
    let (frame_w, frame_h, _) = frame_px(&rig, AspectRatio::FourByThree);
    start_quicktake(&mut rig);
    rig.run(ramp_ms(&rig) + 200);
    assert_eq!(
        bars_in(&rig.last, frame_h, frame_w).len(),
        2,
        "маска полностью включена"
    );

    // Палец отпущен до замка: запись QuickTake останавливается, фаза сбрасывается.
    let shutter = rig.shutter_center();
    rig.now_ms += FRAME_MS;
    rig.touch(TouchPhase::Ended, shutter, rig.now_ms);
    rig.frame();
    assert!(
        !rig.screen.state().video().quicktake().is_active(),
        "QuickTake закончился"
    );
    let stopped_at = rig.now_ms;
    let mut opacities = Vec::new();
    while rig.now_ms < stopped_at + ramp_ms(&rig) + 200 {
        rig.now_ms += FRAME_MS;
        let bars = bars_in(rig.frame(), frame_h, frame_w);
        opacities.push(bars.first().map_or(0.0, |bar| bar.opacity));
    }
    assert!(
        opacities.windows(2).all(|pair| pair[1] <= pair[0] + 1e-6),
        "затемнение только убывает: {opacities:?}"
    );
    assert_eq!(*opacities.last().expect("серия"), 0.0, "к концу рампы маски нет");
    assert!(bars_in(&rig.last, frame_h, frame_w).is_empty());
}

#[test]
fn square_photo_gets_a_wider_mask_by_the_same_formula() {
    let mut rig = photo_rig(AspectRatio::Square);
    let (frame_w, frame_h, _) = frame_px(&rig, AspectRatio::Square);
    start_quicktake(&mut rig);
    rig.run(ramp_ms(&rig) + 200);
    let bars = bars_in(&rig.last, frame_h, frame_w);
    assert_eq!(bars.len(), 2, "{bars:?}");
    let window = file_window_in_photo_frame(PhotoFrameShape::Square);
    for bar in &bars {
        assert!(near(bar.width, frame_w * window.start, 1.5), "{bar:?}");
    }
}

#[test]
fn sixteen_by_nine_photo_needs_no_mask_because_the_frame_is_already_the_file() {
    let mut rig = photo_rig(AspectRatio::SixteenByNine);
    let (frame_w, frame_h, _) = frame_px(&rig, AspectRatio::SixteenByNine);
    start_quicktake(&mut rig);
    rig.run(ramp_ms(&rig) + 200);
    assert!(
        bars_in(&rig.last, frame_h, frame_w).is_empty(),
        "кадр 16:9 уже равен кадру файла: затемнять нечего"
    );
}

#[test]
fn every_photo_aspect_maps_to_the_source_frame_the_render_is_armed_with() {
    assert_eq!(
        AspectRatio::FourByThree.quicktake_source_frame(),
        VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree)
    );
    assert_eq!(
        AspectRatio::Square.quicktake_source_frame(),
        VideoSourceFrame::PhotoFrame(PhotoFrameShape::Square)
    );
    assert_eq!(
        AspectRatio::SixteenByNine.quicktake_source_frame(),
        VideoSourceFrame::MatchesFile
    );
}
