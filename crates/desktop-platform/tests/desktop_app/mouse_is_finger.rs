//! Мышь — это палец (FR116): нажатие мышью и щипок колесом доходят до экрана тем же путём, что касания пальцем на
//! телефоне, и экран отвечает на них одинаково. Сравниваются два одинаковых приложения: одно ведёт мышь, другое —
//! касания пальцем (события `Touch` оболочки, как от Android). Их снимки после каждого шага обязаны совпасть.
//!
//! Щипок здесь доказывает только «ничего лишнего»: без камеры зум недоступен (FR115), и экран обязан не измениться.
//! Что колесо экран получает именно как щипок двумя пальцами с растущим масштабом, доказывает юнит-тест
//! `input::pointer_gesture_tests` настоящим распознавателем жестов; зум щипком мыши — тест `sim-08` с камерой.

use std::time::Duration;

use desktop_platform::app::control::DesktopControl;
use desktop_platform::input::pointer::PointerInput;
use desktop_platform::window_fit::{CursorMapping, CursorPlacement};
use gpu_vulkan::swapchain::ScreenImage;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};

use super::support::{
    DataDir, SETTLE, changed_pixels, click, gpu_turn, launch_and_show, max_channel_difference, points, save_preview,
    snapshot_at_rest, stop, yellow_pixels,
};

/// Полоса капсулы режимов внизу экрана: где видно, какой режим выбран.
const MODE_CAPSULE: (u32, u32, u32, u32) = (0, 2200, 1080, 2340);
/// Слева вверху: в видеорежиме здесь появляется плашка формата записи («4K · 60»), в фото-режиме пусто.
const VIDEO_FORMAT_PILL: (u32, u32, u32, u32) = (20, 270, 380, 360);
/// Полуразвод пальцев щипка: как начальный полуразвод щипка мышью (120 px) и его конец после трёх строк колеса.
const PINCH_START_HALF_PX: f32 = 120.0;
const PINCH_END_HALF_PX: f32 = 180.0;
/// Наибольшая допустимая разница канала между снимками мыши и пальца: остаток пружины анимации капсулы режимов
/// (доезжает до покоя асимптотически, фаза кадров у двух приложений своя) — до 2/255 у подписей. Другое состояние
/// экрана даёт там разницу в сотни.
const SPRING_RESIDUE: u8 = 3;
/// Шаг времени касаний пальцем.
const FINGER_STEP: Duration = Duration::from_millis(16);

/// Что прошли оба приложения: снимки до всего, после щипка, после нажатия «VIDEO».
struct Walk {
    start: std::sync::Arc<ScreenImage>,
    after_pinch: std::sync::Arc<ScreenImage>,
    after_video: std::sync::Arc<ScreenImage>,
}

#[test]
fn mouse_click_and_wheel_pinch_change_the_screen_exactly_as_finger_touches_do() {
    let _turn = gpu_turn();
    let Some(mouse) = walk("mouse", drive_with_mouse) else {
        return;
    };
    let Some(finger) = walk("finger", drive_with_fingers) else {
        return;
    };

    // Нажатие на «VIDEO» действительно сменило режим: капсула сдвинулась (выделенная метка теперь VIDEO) и
    // появилась плашка формата видеозаписи.
    assert!(
        changed_pixels(&mouse.start, &mouse.after_video, MODE_CAPSULE) > 500,
        "капсула режимов не изменилась после нажатия"
    );
    assert!(
        changed_pixels(&mouse.start, &mouse.after_video, VIDEO_FORMAT_PILL) > 200,
        "плашка формата видеозаписи не появилась"
    );
    assert!(
        yellow_pixels(&mouse.after_video, MODE_CAPSULE) > 50,
        "выбранный режим выделен жёлтым"
    );
    // Щипок: камеры нет, зум недоступен (FR115) — экран отвечает отказом, картинка не меняется.
    assert_eq!(changed_pixels(&mouse.start, &mouse.after_pinch, (0, 0, 1080, 2412)), 0);

    // Мышь и палец дали одно и то же на каждом шаге.
    for (step, from_mouse, from_finger) in [
        ("старт", &mouse.start, &finger.start),
        ("щипок", &mouse.after_pinch, &finger.after_pinch),
        ("VIDEO", &mouse.after_video, &finger.after_video),
    ] {
        let difference = max_channel_difference(from_mouse, from_finger, (0, 0, 1080, 2412));
        assert!(
            difference <= SPRING_RESIDUE,
            "шаг «{step}»: снимок мыши отличается от снимка пальца на {difference}/255"
        );
    }
}

/// Запускает приложение и проводит его по шагам выбранным вводом.
fn walk(label: &str, drive: fn(&DesktopControl, Step)) -> Option<Walk> {
    let data = DataDir::new(label);
    let app = launch_and_show(&data)?;
    // Каждый снимок — в покое: сравниваются состояния экрана, а не фазы анимаций (под нагрузкой они плывут).
    let start = snapshot_at_rest(&app.control);
    drive(&app.control, Step::Pinch);
    let after_pinch = snapshot_at_rest(&app.control);
    drive(&app.control, Step::TapVideo);
    let after_video = snapshot_at_rest(&app.control);
    save_preview(&format!("{label}_after_video"), &after_video);
    stop(app);
    Some(Walk {
        start,
        after_pinch,
        after_video,
    })
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Pinch,
    TapVideo,
}

fn drive_with_mouse(control: &DesktopControl, step: Step) {
    match step {
        Step::Pinch => {
            let (x_px, y_px) = points::VIEWFINDER_CENTER;
            let mapping = CursorMapping {
                point: SurfacePoint { x_px, y_px },
                placement: CursorPlacement::Inside,
            };
            control.pointer(PointerInput::Moved(mapping)).expect("курсор");
            for _ in 0..3 {
                control.pointer(PointerInput::Wheel { lines: 1.0 }).expect("колесо");
                std::thread::sleep(FINGER_STEP);
            }
            // Конец щипка колесом — по простою: кадр окна после паузы закрывает жест.
            std::thread::sleep(Duration::from_millis(250));
            control.on_frame().expect("кадр окна");
        }
        Step::TapVideo => click(control, points::MODE_VIDEO),
    }
}

fn drive_with_fingers(control: &DesktopControl, step: Step) {
    match step {
        Step::Pinch => {
            let (center_x, center_y) = points::VIEWFINDER_CENTER;
            let fingers = [PointerId::new(1), PointerId::new(2)];
            let place = |half: f32, finger: usize| SurfacePoint {
                x_px: if finger == 0 { center_x - half } else { center_x + half },
                y_px: center_y,
            };
            for (finger, pointer) in fingers.iter().enumerate() {
                touch(control, *pointer, TouchPhase::Began, place(PINCH_START_HALF_PX, finger));
            }
            for step in 1..=3 {
                std::thread::sleep(FINGER_STEP);
                let half = PINCH_START_HALF_PX + (PINCH_END_HALF_PX - PINCH_START_HALF_PX) * step as f32 / 3.0;
                for (finger, pointer) in fingers.iter().enumerate() {
                    touch(control, *pointer, TouchPhase::Moved, place(half, finger));
                }
            }
            for (finger, pointer) in fingers.iter().enumerate() {
                touch(control, *pointer, TouchPhase::Ended, place(PINCH_END_HALF_PX, finger));
            }
        }
        Step::TapVideo => {
            let (x_px, y_px) = points::MODE_VIDEO;
            let at = SurfacePoint { x_px, y_px };
            touch(control, PointerId::new(0), TouchPhase::Began, at);
            std::thread::sleep(Duration::from_millis(40));
            touch(control, PointerId::new(0), TouchPhase::Ended, at);
            std::thread::sleep(SETTLE);
        }
    }
}

fn touch(control: &DesktopControl, pointer: PointerId, phase: TouchPhase, position: SurfacePoint) {
    control
        .finger(TouchSample {
            pointer,
            phase,
            position,
            time: control.now(),
        })
        .expect("касание пальцем");
}
