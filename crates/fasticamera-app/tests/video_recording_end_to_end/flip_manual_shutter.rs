//! Ручная выдержка и переворот камеры насквозь (sim-04d, решение владельца 19.12.2026): настоящий экран, настоящая
//! служба видео и настоящий движок камеры над подставным железом.
//!
//! Тесты экрана проверяют, что команда «верни 1/40» отправлена. Этого мало: движок при каждой смене камеры сам зажимает
//! свою ручную выдержку пределом кадра, и вернувшееся значение могло бы тут же быть урезано снова, если команда экрана
//! обгонит смену частоты. Поэтому здесь судится то, с чем движок остался ПОСЛЕ взвода превью новой камеры.

use std::num::NonZeroU64;

use camera_contract::control::{Control, ExposureTime};
use camera_contract::ids::LensFacing;
use camera_screen::ScreenAction;

use super::preview_arming::{arms, camera_setup, enter_video_and_wait_armed, stand_with_settle};
use super::screen_stand::ScreenStand;

/// Выдержка человека, которая не помещается в кадр 60 к/с, но помещается в кадр 30 к/с.
const ONE_FORTIETH_NS: u64 = 25_000_000;
/// Длительность кадра 60 к/с с запасом на округление частоты.
const FRAME_60_NS: u64 = 16_700_000;

fn shutter(nanos: u64) -> ExposureTime {
    ExposureTime::from_nonzero_nanos(NonZeroU64::new(nanos).expect("ненулевая выдержка"))
}

/// Переворачивает камеру кнопкой экрана и ждёт, пока превью видео взведено уже под новую камеру.
fn flip_and_wait_armed(stand: &mut ScreenStand, to: LensFacing, camera_fps: u32, armed_count: usize) {
    let at = stand.at_now();
    stand.send_action(ScreenAction::FlipCameraRequested { at });
    stand.pump_until(
        "превью взведено под новую камеру на её частоте",
        |s| {
            let status = s.handle.status();
            status.lens.active.as_ref().map(|lens| lens.facing) == Some(to)
                && camera_setup(s)
                    .stream
                    .is_some_and(|mode| mode.frame_rate.frames_per_second() == camera_fps)
                && arms(s) == armed_count
        },
    );
    stand.complete_camera_frames(2);
    stand.ui_frames(4);
}

fn engine_shutter(stand: &ScreenStand) -> Control<ExposureTime> {
    stand.handle.status().three_a.controls.shutter
}

#[test]
fn the_engine_is_left_with_the_humans_shutter_after_a_flip_to_the_faster_camera_and_back() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    flip_and_wait_armed(&mut stand, LensFacing::Front, 30, 2);

    stand.send_action(ScreenAction::ManualExposureButtonTapped);
    stand.send_action(ScreenAction::ManualShutterDragged(shutter(ONE_FORTIETH_NS)));
    stand.pump_until("движок принял 1/40 человека", |s| {
        engine_shutter(s) == Control::Manual(shutter(ONE_FORTIETH_NS))
    });

    flip_and_wait_armed(&mut stand, LensFacing::Back, 60, 3);
    let Control::Manual(on_back) = engine_shutter(&stand) else {
        panic!("выдержка осталась ручной");
    };
    assert!(
        on_back <= shutter(FRAME_60_NS),
        "на 60 к/с выдержка не длиннее кадра: {on_back:?}"
    );

    flip_and_wait_armed(&mut stand, LensFacing::Front, 30, 4);
    assert_eq!(
        engine_shutter(&stand),
        Control::Manual(shutter(ONE_FORTIETH_NS)),
        "на фронтальной снова выдержка человека, а не урезанная под заднюю камеру"
    );
}
