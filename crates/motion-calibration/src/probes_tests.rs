use super::*;

#[test]
fn shifts_are_read_where_the_layout_says() {
    let layout = ProbeLayout::new(FrameWindow::at_buffer_corner(400.0, 300.0), 0.1);
    assert_eq!(layout.point(Probe::Center), BufferPoint::new(200.0, 150.0));
    assert_eq!(layout.point(Probe::CornerBottomRight), BufferPoint::new(360.0, 270.0));
    assert_eq!(layout.point(Probe::TopThird), BufferPoint::new(200.0, 50.0));
    assert_eq!(layout.point(Probe::BottomThird), BufferPoint::new(200.0, 250.0));
}

#[test]
fn pure_translation_has_equal_shift_everywhere_and_no_top_bottom_difference() {
    let layout = ProbeLayout::new(FrameWindow::at_buffer_corner(400.0, 300.0), 0.1);
    let shifts = ProbeShifts::of(&TargetToReference::translation(3.0, -4.0), &layout);
    for probe in Probe::ALL {
        assert_eq!(shifts.at(probe), Shift { x: 3.0, y: -4.0 });
    }
    assert_eq!(shifts.at(Probe::Center).norm(), 5.0);
    assert!(shifts.top_minus_bottom_norm() < 1e-12);
}

#[test]
fn row_dependent_shift_shows_up_in_top_minus_bottom() {
    // Сдвиг по x растёт с номером строки: 0,01 px на строку → между серединами третей 200 строк = 2 px.
    let skewed = TargetToReference {
        matrix: [[1.0, 0.01, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };
    let layout = ProbeLayout::new(FrameWindow::at_buffer_corner(400.0, 300.0), 0.1);
    let shifts = ProbeShifts::of(&skewed, &layout);
    assert!((shifts.top_minus_bottom_norm() - 2.0).abs() < 1e-9);
    let difference = shifts.minus(&ProbeShifts::of(&TargetToReference::IDENTITY, &layout));
    assert_eq!(difference, shifts, "разность с нулевым переносом не меняет сдвиги");
    assert!((shifts.worst_corner_norm() - (0.01f64 * 270.0)).abs() < 1e-9);
}

#[test]
fn points_follow_a_window_that_does_not_start_at_the_buffer_corner() {
    // Окно 400×300 с началом (8, 6): все точки сдвинуты на начало окна, а не стоят от угла буфера.
    let window = FrameWindow {
        origin: BufferPoint::new(8.0, 6.0),
        width: 400.0,
        height: 300.0,
    };
    let layout = ProbeLayout::new(window, 0.1);
    assert_eq!(layout.point(Probe::Center), BufferPoint::new(208.0, 156.0));
    assert_eq!(layout.point(Probe::CornerTopLeft), BufferPoint::new(48.0, 36.0));
    assert_eq!(window.center(), layout.point(Probe::Center));
    assert!((window.half_diagonal() - 250.0).abs() < 1e-12);
}
