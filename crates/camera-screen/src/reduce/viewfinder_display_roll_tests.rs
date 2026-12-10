//! Тап и квадрат фокуса в `VIDEO + Horizon` с поворотом показа: точка экрана переводится в кадр и обратно с учётом
//! угла и увеличения, которые рендер реально отдал компоновщику. Без поворота перевод прежний — до последнего бита.

use camera_contract::three_a::SensorPoint;
use ui_core::geometry::{Point, Rect};
use video_contract::StabilizationMode;

use crate::action::ScreenAction;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::focus::FocusIndicator;
use crate::level_horizon::{HorizonLeveling, HorizonReferenceState, VideoHorizonFacts};
use crate::modes::CaptureMode;
use crate::settings::AspectRatio;
use crate::test_support::{Screen, at_ms, facts_with_point, settings_facts};

/// Экран в режиме VIDEO со стабилизацией `Horizon`.
fn horizon_screen() -> Screen {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| {
        settings.video.stabilization.mode = StabilizationMode::Horizon;
    }));
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert!(screen.state.is_horizon_level_mode());
    screen
}

/// Факты кадра с поворотом показа `degrees` (по часовой) и увеличением `zoom`.
fn roll_facts(degrees: f32, zoom: f32) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: degrees.to_radians(),
        display_zoom: zoom,
        file_tilt_rad: Some(0.0),
        leveling: HorizonLeveling::Level,
        reference: HorizonReferenceState::Available,
    }
}

fn horizon_screen_with_roll(degrees: f32, zoom: f32) -> Screen {
    let mut screen = horizon_screen();
    screen.step(ScreenAction::VideoHorizonFactsChanged {
        facts: Some(roll_facts(degrees, zoom)),
        at: at_ms(0),
    });
    screen
}

/// Рамка видоискателя в режиме VIDEO (16:9).
fn video_frame(screen: &Screen) -> Rect {
    screen
        .state
        .layout()
        .expect("раскладка")
        .frame_rect(AspectRatio::SixteenByNine)
}

/// Точка сенсора, в которую тап по `point` наводит камеру.
fn tapped_sensor(screen: &mut Screen, point: Point) -> SensorPoint {
    let transition = screen.step(ScreenAction::ViewfinderTapped { point, at: at_ms(10) });
    match transition.effects.as_slice() {
        [Effect::Camera(ScreenCameraIntent::FocusAndExposeAt(sensor))] => *sensor,
        other => panic!("ждали FocusAndExposeAt, получили {other:?}"),
    }
}

fn assert_same_sensor_point(actual: SensorPoint, expected: SensorPoint, context: &str) {
    assert!(
        (actual.x() - expected.x()).abs() < 1e-5 && (actual.y() - expected.y()).abs() < 1e-5,
        "{context}: получено ({}, {}), ждали ({}, {})",
        actual.x(),
        actual.y(),
        expected.x(),
        expected.y()
    );
}

#[test]
fn a_tap_under_a_rolled_picture_focuses_the_frame_point_the_user_sees_under_the_finger() {
    let (degrees, zoom) = (10.0_f32, 1.2_f32);
    let mut rolled = horizon_screen_with_roll(degrees, zoom);
    let frame = video_frame(&rolled);
    let tap = Point::new(frame.center().x + frame.size.width / 4.0, frame.center().y);

    let sensor_under_roll = tapped_sensor(&mut rolled, tap);

    // Ожидание считается от первых принципов (формула компоновщика, `+10°` по часовой): тап правее центра попадает в
    // точку кадра правее центра и ВЫШЕ его. Эту точку кадра берёт тот же перевод экрана БЕЗ поворота.
    let dx = frame.size.width / 4.0;
    let theta = f64::from(degrees).to_radians();
    let frame_point = Point::new(
        frame.center().x + dx * theta.cos() / f64::from(zoom),
        frame.center().y - dx * theta.sin() / f64::from(zoom),
    );
    let mut plain = horizon_screen();
    let expected = tapped_sensor(&mut plain, frame_point);
    assert_same_sensor_point(sensor_under_roll, expected, "тап под поворотом +10°");

    // И это НЕ та точка, что дал бы тап без поворота: иначе поворот в тапе просто игнорируется.
    let ignoring_roll = tapped_sensor(&mut plain, tap);
    let moved = (sensor_under_roll.x() - ignoring_roll.x()).abs() + (sensor_under_roll.y() - ignoring_roll.y()).abs();
    assert!(
        moved > 0.01,
        "поворот обязан сместить точку фокуса, а сместил на {moved}"
    );
}

#[test]
fn the_focus_marker_is_drawn_where_the_rolled_picture_shows_the_focused_point() {
    for (degrees, zoom) in [(10.0_f32, 1.2_f32), (-17.0, 1.35)] {
        let mut screen = horizon_screen_with_roll(degrees, zoom);
        let frame = video_frame(&screen);
        // Палец на экране в точке `finger`; кадр под ним — по формуле компоновщика (считается здесь, независимо от кода).
        let finger = Point::new(
            frame.center().x - frame.size.width / 5.0,
            frame.center().y + frame.size.height / 6.0,
        );
        let (dx, dy) = (finger.x - frame.center().x, finger.y - frame.center().y);
        let theta = f64::from(degrees).to_radians();
        let (c, s) = (theta.cos() / f64::from(zoom), theta.sin() / f64::from(zoom));
        let frame_point = Point::new(frame.center().x + c * dx + s * dy, frame.center().y - s * dx + c * dy);
        // Камера сообщает точку сенсора, лежащую в этой точке кадра (перевод кадра в сенсор — без поворота).
        let mut plain = horizon_screen();
        let sensor = tapped_sensor(&mut plain, frame_point);

        screen.step(ScreenAction::CameraFactsChanged(facts_with_point(sensor, 1)));

        let FocusIndicator::Shown { at, .. } = screen.state.focus().indicator() else {
            panic!("квадрат фокуса должен появиться на экране");
        };
        assert!(
            at.distance_to(finger) < 1e-3,
            "{degrees}°: квадрат нарисован в {at:?}, а эта точка кадра на экране под пальцем в {finger:?}"
        );
    }
}

#[test]
fn a_tap_and_the_marker_it_produces_agree_under_a_roll() {
    // Тап → точка сенсора → камера подтверждает её → квадрат там же, где палец (прямой и обратный перевод согласованы).
    let mut screen = horizon_screen_with_roll(-12.0, 1.3);
    let frame = video_frame(&screen);
    let tap = Point::new(
        frame.center().x + frame.size.width / 3.0,
        frame.center().y - frame.size.height / 5.0,
    );
    let sensor = tapped_sensor(&mut screen, tap);
    screen.step(ScreenAction::CameraFactsChanged(facts_with_point(sensor, 1)));
    let FocusIndicator::Shown { at, .. } = screen.state.focus().indicator() else {
        panic!("квадрат фокуса должен остаться на экране");
    };
    assert!(at.distance_to(tap) < 1e-3, "квадрат в {at:?}, палец в {tap:?}");
}

#[test]
fn a_camera_point_pushed_off_screen_by_the_roll_hides_the_marker_instead_of_drawing_it_outside() {
    let mut screen = horizon_screen_with_roll(30.0, 1.5);
    let frame = video_frame(&screen);
    // Угол кадра без поворота (в его системе точка внутри кадра), но под поворотом 30° с увеличением 1,5 она за рамкой.
    let mut plain = horizon_screen();
    let corner = Point::new(frame.min_x() + 0.5, frame.min_y() + 0.5);
    let corner_sensor = tapped_sensor(&mut plain, corner);

    screen.step(ScreenAction::CameraFactsChanged(facts_with_point(corner_sensor, 1)));

    assert_eq!(
        screen.state.focus().indicator(),
        FocusIndicator::Hidden,
        "точка, которой на экране не видно, не рисуется"
    );
}

#[test]
fn without_a_roll_the_tap_mapping_is_bit_for_bit_the_old_one() {
    let mut without_facts = horizon_screen();
    let frame = video_frame(&without_facts);
    // Рендер сообщил «поворот нулевой, увеличения нет»: перевод не отличается от перевода без фактов вовсе.
    let mut level = horizon_screen_with_roll(0.0, 1.0);
    for point in [
        frame.center(),
        Point::new(frame.min_x() + 3.3, frame.min_y() + 7.7),
        Point::new(frame.max_x() - 0.9, frame.center().y + 11.1),
    ] {
        let old = tapped_sensor(&mut without_facts, point);
        let new = tapped_sensor(&mut level, point);
        assert_eq!(old.x().to_bits(), new.x().to_bits(), "x у {point:?}");
        assert_eq!(old.y().to_bits(), new.y().to_bits(), "y у {point:?}");
    }
}

#[test]
fn leaving_video_horizon_drops_the_roll_so_a_photo_tap_is_not_rotated() {
    let mut screen = horizon_screen_with_roll(25.0, 1.4);
    screen.step(ScreenAction::ModeSelected(CaptureMode::Photo));
    let point = screen.current_frame_center();
    let mut fresh = Screen::ready();
    assert_eq!(
        tapped_sensor(&mut screen, point).x().to_bits(),
        tapped_sensor(&mut fresh, point).x().to_bits(),
        "поворот из прошлого режима не должен ломать тап в PHOTO"
    );
}
