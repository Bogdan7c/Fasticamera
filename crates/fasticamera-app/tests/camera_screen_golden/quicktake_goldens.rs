//! GPU golden рамки QuickTake (решение владельца F1): настоящее удержание затвора в `PHOTO` →
//! `CameraScreen` → `DrawList` → `UiRenderer` (Mesa RADV) поверх синтетического «фото» → readback.
//!
//! Смысловые проверки идут по пикселям, без эталона: внутри окна `16:9` кадр такой же, как без QuickTake, а вне окна
//! (полосы слева и справа на портрете) он затемнён на глубину из конфига. Эталон `quicktake_mask_*.pam` закрепляет
//! целый кадр.

use camera_screen::modes::CaptureMode;
use camera_screen::settings::AspectRatio;
use camera_screen::tools::{ToolId, ToolOption};
use camera_screen::{ScreenAction, ScreenConfig, VideoFacts};
use ui_core::geometry::Point;
use video_contract::{PhotoFrameShape, RecordingState, file_window_in_photo_frame};

use crate::driver::{SETTLE_MS, ScreenDriver, WIDTH_PX, live_facts};
use crate::golden_files::check_golden;
use crate::render_rig::{RenderRig, Snapshot, ViewfinderRectPx};
use crate::{frame_rect_px, with_rig};

/// Сколько держим палец после старта QuickTake: рампа маски (250 мс) плюс запас на кадры.
const MASK_SETTLED_MS: i64 = 600;
/// Сколько держим палец до старта: порог долгого касания затвора.
const QUICKTAKE_HOLD_MS: i64 = 560;

/// Экран в `PHOTO` с готовым видео и выбранным соотношением `aspect`.
fn photo_driver(aspect: AspectRatio) -> ScreenDriver {
    let mut driver = ScreenDriver::new();
    driver.act(ScreenAction::CameraFactsChanged(live_facts()));
    driver.act(ScreenAction::VideoFactsChanged(VideoFacts {
        recording_state: RecordingState::Idle,
        ..VideoFacts::default()
    }));
    if aspect != AspectRatio::FourByThree {
        driver.act(ScreenAction::ControlsMenuOpenRequested);
        driver.act(ScreenAction::ControlsItemSelected(ToolId::Aspect));
        driver.act(ScreenAction::SubmenuOptionSelected(ToolOption::Aspect(aspect)));
        driver.act(ScreenAction::ControlsMenuCloseRequested);
    }
    driver.run(SETTLE_MS);
    driver.drain_effects();
    assert_eq!(driver.screen().state().settings().aspect, aspect);
    assert_eq!(driver.screen().state().mode(), CaptureMode::Photo);
    driver
}

fn render_photo(rig: &mut RenderRig, driver: &ScreenDriver, aspect: AspectRatio) -> Snapshot {
    let (x0, y0, x1, y1) = frame_rect_px(driver, aspect);
    rig.render(
        driver.list(),
        ViewfinderRectPx {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        },
    )
}

/// Центр затвора, pt (из раскладки: кнопка в нижнем ряду).
fn shutter_center_pt(driver: &ScreenDriver) -> Point {
    let layout = driver.screen().state().layout().expect("раскладка");
    let config = ScreenConfig::default().widgets;
    let shift = layout.bottom_anchor_shift_pt();
    Point::new(
        config.bottom.shutter_center_x_pt,
        config.bottom.shutter_center_y_pt + shift,
    )
}

/// Рисует кадр без QuickTake и с QuickTake (палец удержан) и сверяет окно и полосы по пикселям.
fn check_mask(name: &str, aspect: AspectRatio, shape: PhotoFrameShape) {
    with_rig(|rig| {
        let mut driver = photo_driver(aspect);
        let baseline = render_photo(rig, &driver, aspect);

        let shutter = shutter_center_pt(&driver);
        driver.press_and_hold(shutter, QUICKTAKE_HOLD_MS);
        assert!(
            driver.screen().state().video().quicktake().is_active(),
            "удержание затвора запустило QuickTake"
        );
        driver.run(MASK_SETTLED_MS);
        let masked = render_photo(rig, &driver, aspect);

        let (x0, y0, x1, y1) = frame_rect_px(&driver, aspect);
        let frame_w = (x1 - x0) as f32;
        let window = file_window_in_photo_frame(shape);
        let window_x0 = x0 + (frame_w * window.start).round() as u32;
        let window_x1 = x0 + (frame_w * window.end()).round() as u32;
        // Отступ от краёв окна: сглаживание границы полосы не должно влиять на проверку.
        let margin = 6;
        let inside = (window_x0 + margin, y0 + margin, window_x1 - margin, y1 - margin);
        let left_bar = (x0 + margin, y0 + margin, window_x0 - margin, y1 - margin);
        let right_bar = (window_x1 + margin, y0 + margin, x1 - margin, y1 - margin);

        // Внутри окна кадр тот же, что без QuickTake (интерфейс поверх кадра в этих окнах не лежит).
        let inside_diff = masked.mean_difference_in(&baseline, inside);
        assert!(inside_diff < 0.01, "окно 16:9 не затемнено: разница {inside_diff}");
        // Полосы затемнены: средняя разница с базой заметная, а яркость упала в разы.
        for (side, bar) in [("левая", left_bar), ("правая", right_bar)] {
            let diff = masked.mean_difference_in(&baseline, bar);
            assert!(diff > 0.05, "{side} полоса затемнена: разница {diff}");
            let (before, after) = (mean_luma(&baseline, bar), mean_luma(&masked, bar));
            assert!(
                after < before * 0.7 && after > before * 0.2,
                "{side} полоса: яркость {before} -> {after} (затемнение, но не чёрный провал)"
            );
        }
        // Окно между полосами — кадр 16:9 в портрете: ширина/высота = 9/16.
        let window_ratio = (window_x1 - window_x0) as f32 / (y1 - y0) as f32;
        let expected = match shape {
            PhotoFrameShape::FourByThree | PhotoFrameShape::Square => 9.0 / 16.0,
        };
        assert!((window_ratio - expected).abs() < 0.01, "окно {window_ratio} ≠ 9:16");
        check_golden(name, &masked);
    });
}

/// Средняя яркость окна.
fn mean_luma(snapshot: &Snapshot, window: (u32, u32, u32, u32)) -> f32 {
    let (x0, y0, x1, y1) = window;
    let mut sum = 0.0_f32;
    let mut count = 0.0_f32;
    for y in y0..y1 {
        for x in x0..x1.min(WIDTH_PX) {
            sum += snapshot.luma(x, y);
            count += 1.0;
        }
    }
    sum / count
}

#[test]
fn quicktake_mask_4x3() {
    check_mask(
        "quicktake_mask_4x3",
        AspectRatio::FourByThree,
        PhotoFrameShape::FourByThree,
    );
}

#[test]
fn quicktake_mask_square() {
    check_mask("quicktake_mask_square", AspectRatio::Square, PhotoFrameShape::Square);
}

#[test]
fn quicktake_in_sixteen_by_nine_has_no_mask() {
    with_rig(|rig| {
        let mut driver = photo_driver(AspectRatio::SixteenByNine);
        let baseline = render_photo(rig, &driver, AspectRatio::SixteenByNine);
        let shutter = shutter_center_pt(&driver);
        driver.press_and_hold(shutter, QUICKTAKE_HOLD_MS);
        assert!(driver.screen().state().video().quicktake().is_active());
        driver.run(MASK_SETTLED_MS);
        let masked = render_photo(rig, &driver, AspectRatio::SixteenByNine);
        let (x0, y0, x1, y1) = frame_rect_px(&driver, AspectRatio::SixteenByNine);
        // Краевые полосы кадра: ровно там, где на кадре `4:3` лежало бы затемнение (интерфейс сверху и снизу кадра в
        // эти окна не заходит).
        let (frame_w, frame_h) = ((x1 - x0) as f32, (y1 - y0) as f32);
        let rows = (y0 + (frame_h * 0.3) as u32, y0 + (frame_h * 0.6) as u32);
        let edge = (frame_w * 0.1) as u32;
        let left_edge = (x0 + 6, rows.0, x0 + edge, rows.1);
        let right_edge = (x1 - edge, rows.0, x1 - 6, rows.1);
        for strip in [left_edge, right_edge] {
            assert!(
                masked.mean_difference_in(&baseline, strip) < 0.01,
                "кадр 16:9 равен кадру файла: затемнять нечего"
            );
        }
    });
}
