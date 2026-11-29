//! Геометрия вида на стороне окна: ступени увеличения, «пиксель под курсором стоит на месте», сдвиг, колесо,
//! хват шторки. Чистые функции в физических пикселях области кадра — проверяются без окна.
//!
//! Раскладку «окно → кадр» считает [`Placement`] из `view`: движок и окно берут одну и ту же математику,
//! поэтому здесь нет второй копии формул — только вычисления нового центра вида.

use crate::view::{Panel, PixelExtent, Placement, Rotation, ViewTransform, Zoom};

/// Ступени увеличения колесом: вписать, затем проценты.
pub(super) const ZOOM_LADDER: [Zoom; 5] = [
    Zoom::Fit,
    Zoom::Percent(100),
    Zoom::Percent(200),
    Zoom::Percent(400),
    Zoom::Percent(800),
];

/// Сколько точек колеса даёт один щелчок (для тачпадов, которые шлют точки, а не щелчки).
pub(super) const WHEEL_POINTS_PER_NOTCH: f32 = 50.0;

/// Сколько щелчков в странице колеса.
pub(super) const WHEEL_NOTCHES_PER_PAGE: f32 = 3.0;

/// Куда двигаем масштаб.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ZoomDirection {
    /// Крупнее.
    In,
    /// Мельче.
    Out,
}

/// Следующая ступень лестницы; на краях остаётся на месте. Масштаб не из лестницы уходит на ближайшую
/// ступень в нужную сторону.
pub(super) fn step_zoom(current: Zoom, direction: ZoomDirection) -> Zoom {
    let rank = |zoom: Zoom| match zoom {
        Zoom::Fit => 0,
        Zoom::Percent(percent) => percent,
    };
    let current_rank = rank(current);
    match direction {
        ZoomDirection::In => ZOOM_LADDER
            .iter()
            .copied()
            .find(|step| rank(*step) > current_rank)
            .unwrap_or(current),
        ZoomDirection::Out => ZOOM_LADDER
            .iter()
            .rev()
            .copied()
            .find(|step| rank(*step) < current_rank)
            .unwrap_or(current),
    }
}

/// Центр вида внутри кадра: центр не уходит за границы кадра.
pub(super) fn clamp_center(center: [f64; 2], frame: PixelExtent) -> [f64; 2] {
    [
        center[0].clamp(0.0, f64::from(frame.width)),
        center[1].clamp(0.0, f64::from(frame.height)),
    ]
}

/// Вид после смены масштаба так, чтобы точка кадра под курсором осталась под ним (насколько позволяют границы).
/// `panel` — панель под курсором в виде ДО смены, `cursor` — физические пиксели области кадра.
pub(super) fn zoom_about_cursor(panel: &Panel, cursor: [u32; 2], new_zoom: Zoom, frame: PixelExtent) -> ViewTransform {
    let Zoom::Percent(percent) = new_zoom else {
        return ViewTransform::fit_rotated(frame, panel.rotation);
    };
    let new_scale = f64::from(percent) / 100.0;
    // Точка кадра под курсором сейчас; именно её нужно оставить под курсором.
    let anchor = panel.frame_point(cursor[0], cursor[1]);
    let panel_center_x = f64::from(panel.left) + f64::from(panel.width) / 2.0;
    let panel_center_y = f64::from(panel.height) / 2.0;
    // Смещение курсора от центра панели — в осях экрана; в кадр его переводит поворот показа.
    let [dx, dy] = panel.rotation.screen_to_frame([
        (f64::from(cursor[0]) + 0.5 - panel_center_x) / new_scale,
        (f64::from(cursor[1]) + 0.5 - panel_center_y) / new_scale,
    ]);
    ViewTransform {
        zoom: new_zoom,
        center: clamp_center([anchor[0] - dx, anchor[1] - dy], frame),
        rotation: panel.rotation,
    }
}

/// Сдвиг вида перетаскиванием: кадр едет за курсором, значит центр уходит в обратную сторону (сдвиг мыши — в осях
/// экрана, в кадр его переводит поворот показа).
pub(super) fn pan_center(
    center: [f64; 2],
    drag_px: [f64; 2],
    scale: f64,
    rotation: Rotation,
    frame: PixelExtent,
) -> [f64; 2] {
    let [dx, dy] = rotation.screen_to_frame([drag_px[0] / scale, drag_px[1] / scale]);
    clamp_center([center[0] - dx, center[1] - dy], frame)
}

/// Куда повернуть показ на 90°.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RotationDirection {
    /// По часовой.
    Clockwise,
    /// Против часовой.
    Counterclockwise,
}

/// Панель раскладки под пикселем `cursor` (или первая, если курсор вне панелей).
pub(super) fn panel_under(placement: &Placement, cursor: [u32; 2]) -> Option<Panel> {
    placement
        .panel_at(cursor[0])
        .or_else(|| placement.panels.iter().flatten().next())
        .copied()
}

/// Копит дробные щелчки колеса и отдаёт целые ступени. Положительная ступень — крупнее.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct WheelAccumulator {
    pending: f32,
}

impl WheelAccumulator {
    /// Добавляет щелчки (положительные — «от себя»/приближение) и возвращает целые ступени, набранные ими.
    /// Остаток дробной части остаётся до следующего события.
    pub(super) fn feed(&mut self, notches: f32) -> i32 {
        self.pending += notches;
        let steps = self.pending.trunc();
        self.pending -= steps;
        // Накопленное по модулю меньше миллиарда: приведение безопасно.
        steps as i32
    }
}

/// Что двигает перетаскивание, начатое в данной точке.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum DragTarget {
    /// Ничего (кадр вписан и шторки нет).
    #[default]
    None,
    /// Границу шторки.
    Shutter,
    /// Вид (сдвиг увеличенного кадра).
    Pan,
}

/// Что потащит нажатие в `press_x` (физические пиксели): шторку, если нажали у её границы, иначе сдвиг вида,
/// если кадр увеличен.
pub(super) fn drag_target(press_x: f32, shutter_x: Option<u32>, zoom: Zoom, grab_radius_px: f32) -> DragTarget {
    let near_shutter = shutter_x.is_some_and(|shutter| (press_x - shutter as f32).abs() <= grab_radius_px);
    if near_shutter {
        DragTarget::Shutter
    } else if zoom != Zoom::Fit {
        DragTarget::Pan
    } else {
        DragTarget::None
    }
}

/// Положение шторки (доля ширины) для курсора.
pub(super) fn split_from_cursor(cursor_x: f32, area_width: u32) -> f32 {
    if area_width == 0 {
        return 0.5;
    }
    (cursor_x / area_width as f32).clamp(0.0, 1.0)
}

/// Размер области кадра в физических пикселях по размеру в точках egui (не меньше 1×1: нулевая область
/// движку не нужна).
pub(super) fn physical_extent(width_points: f32, height_points: f32, pixels_per_point: f32) -> PixelExtent {
    // Размер окна в точках конечен и неотрицателен; округление и зажим от нуля — до приведения.
    let to_pixels = |points: f32| (points * pixels_per_point).round().max(1.0) as u32;
    PixelExtent {
        width: to_pixels(width_points),
        height: to_pixels(height_points),
    }
}

/// Физический пиксель области кадра под точкой окна; `None` — точка вне области.
/// `origin` — левый верхний угол области в точках.
pub(super) fn area_pixel(
    point: [f32; 2],
    origin: [f32; 2],
    pixels_per_point: f32,
    area: PixelExtent,
) -> Option<[u32; 2]> {
    let x = ((point[0] - origin[0]) * pixels_per_point).floor();
    let y = ((point[1] - origin[1]) * pixels_per_point).floor();
    let inside = x >= 0.0 && y >= 0.0 && x < area.width as f32 && y < area.height as f32;
    // Приведение float → u32 в Rust насыщающее; значение берётся, только если точка внутри области.
    inside.then_some([x as u32, y as u32])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::ComparisonLayout;
    use crate::view::Side;

    const FRAME: PixelExtent = PixelExtent {
        width: 4000,
        height: 3000,
    };
    const WINDOW: PixelExtent = PixelExtent {
        width: 1000,
        height: 800,
    };

    fn placement(view: ViewTransform) -> Placement {
        Placement::new(WINDOW, FRAME, ComparisonLayout::Single(Side::Left), view)
    }

    #[test]
    fn zoom_ladder_steps_in_and_out_and_stops_at_the_ends() {
        let mut zoom = Zoom::Fit;
        let mut seen = Vec::new();
        for _ in 0..5 {
            zoom = step_zoom(zoom, ZoomDirection::In);
            seen.push(zoom);
        }
        assert_eq!(
            seen,
            [
                Zoom::Percent(100),
                Zoom::Percent(200),
                Zoom::Percent(400),
                Zoom::Percent(800),
                Zoom::Percent(800)
            ]
        );
        assert_eq!(step_zoom(Zoom::Percent(100), ZoomDirection::Out), Zoom::Fit);
        assert_eq!(step_zoom(Zoom::Fit, ZoomDirection::Out), Zoom::Fit);
        // Не с лестницы: 300 % идёт к ближайшей ступени в нужную сторону.
        assert_eq!(step_zoom(Zoom::Percent(300), ZoomDirection::In), Zoom::Percent(400));
        assert_eq!(step_zoom(Zoom::Percent(300), ZoomDirection::Out), Zoom::Percent(200));
    }

    #[test]
    fn frame_pixel_under_cursor_stays_put_when_zooming() {
        let fit = placement(ViewTransform::fit(FRAME));
        let panel = panel_under(&fit, [700, 300]).expect("панель есть");
        let before = panel.frame_point(700, 300);
        let view = zoom_about_cursor(&panel, [700, 300], Zoom::Percent(400), FRAME);
        let zoomed = placement(view);
        let after = zoomed.panels[0].expect("панель есть").frame_point(700, 300);
        assert!((before[0] - after[0]).abs() < 1e-9 && (before[1] - after[1]).abs() < 1e-9);
        // Масштаб действительно сменился: кадр больше окна.
        assert_eq!(zoomed.panels[0].expect("панель есть").scale, 4.0);
    }

    #[test]
    fn zoom_back_to_fit_recenters_the_frame_and_center_stays_inside() {
        let zoomed = placement(ViewTransform {
            zoom: Zoom::Percent(200),
            center: [100.0, 100.0],
            rotation: crate::view::Rotation::None,
        });
        let panel = panel_under(&zoomed, [500, 400]).expect("панель есть");
        assert_eq!(
            zoom_about_cursor(&panel, [500, 400], Zoom::Fit, FRAME),
            ViewTransform::fit(FRAME)
        );
        // Курсор в углу окна у края кадра: центр зажимается границей кадра, не уходит в минус.
        let corner = zoom_about_cursor(&panel, [0, 0], Zoom::Percent(800), FRAME);
        assert!(corner.center[0] >= 0.0 && corner.center[1] >= 0.0);
        assert!(corner.center[0] <= 4000.0 && corner.center[1] <= 3000.0);
    }

    #[test]
    fn pan_moves_center_against_the_drag_and_stays_in_the_frame() {
        // Тянем кадр на 200 пикселей вправо при масштабе 2: центр уходит влево на 100 пикселей кадра.
        assert_eq!(
            pan_center([1000.0, 1000.0], [200.0, 0.0], 2.0, Rotation::None, FRAME),
            [900.0, 1000.0]
        );
        assert_eq!(
            pan_center([10.0, 10.0], [500.0, 500.0], 1.0, Rotation::None, FRAME),
            [0.0, 0.0]
        );
        assert_eq!(
            pan_center([3990.0, 10.0], [-500.0, 0.0], 1.0, Rotation::None, FRAME),
            [4000.0, 10.0]
        );
        // Кадр повёрнут на 90° по часовой: мышь вправо на экране — это шаг вверх по кадру, центр уходит вниз.
        assert_eq!(
            pan_center([1000.0, 1000.0], [200.0, 0.0], 2.0, Rotation::Clockwise90, FRAME),
            [1000.0, 1100.0]
        );
    }

    #[test]
    fn wheel_accumulator_turns_fractions_into_whole_steps() {
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.feed(0.4), 0);
        assert_eq!(wheel.feed(0.4), 0);
        assert_eq!(wheel.feed(0.4), 1);
        // Остаток 0,2 не потерян.
        assert_eq!(wheel.feed(0.8), 1);
        assert_eq!(wheel.feed(-2.0), -2);
        assert_eq!(wheel.feed(0.0), 0);
    }

    #[test]
    fn press_near_shutter_grabs_it_otherwise_pans_only_when_zoomed() {
        assert_eq!(drag_target(505.0, Some(500), Zoom::Fit, 10.0), DragTarget::Shutter);
        assert_eq!(
            drag_target(505.0, Some(500), Zoom::Percent(200), 10.0),
            DragTarget::Shutter
        );
        assert_eq!(drag_target(300.0, Some(500), Zoom::Percent(200), 10.0), DragTarget::Pan);
        assert_eq!(drag_target(300.0, Some(500), Zoom::Fit, 10.0), DragTarget::None);
        assert_eq!(drag_target(500.0, None, Zoom::Fit, 10.0), DragTarget::None);
    }

    #[test]
    fn physical_extent_scales_points_and_never_returns_zero() {
        let extent = physical_extent(500.4, 300.0, 2.0);
        assert_eq!((extent.width, extent.height), (1001, 600));
        let tiny = physical_extent(0.0, 0.2, 1.0);
        assert_eq!((tiny.width, tiny.height), (1, 1));
    }

    #[test]
    fn area_pixel_converts_points_and_rejects_outside() {
        let area = PixelExtent {
            width: 200,
            height: 100,
        };
        // Область начинается в (10, 20) точках, 2 пикселя на точку.
        assert_eq!(area_pixel([10.0, 20.0], [10.0, 20.0], 2.0, area), Some([0, 0]));
        assert_eq!(area_pixel([60.2, 45.0], [10.0, 20.0], 2.0, area), Some([100, 50]));
        assert_eq!(area_pixel([9.9, 30.0], [10.0, 20.0], 2.0, area), None);
        assert_eq!(area_pixel([110.0, 30.0], [10.0, 20.0], 2.0, area), None);
        assert_eq!(area_pixel([20.0, 70.0], [10.0, 20.0], 2.0, area), None);
    }

    #[test]
    fn split_follows_cursor_and_is_clamped() {
        assert_eq!(split_from_cursor(250.0, 1000), 0.25);
        assert_eq!(split_from_cursor(-20.0, 1000), 0.0);
        assert_eq!(split_from_cursor(2000.0, 1000), 1.0);
        assert_eq!(split_from_cursor(10.0, 0), 0.5);
    }
}
