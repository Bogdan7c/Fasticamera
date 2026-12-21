//! Очередь снимков экрана без GPU: цель показа подменена простой моделью «взвод → копия на кадре → готова».
//! Проверяется то, что видит просящий: какой кадр он получает, когда ответ приходит, что с отказом и сроком.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use gpu_vulkan::swapchain::{CaptureArm, DisplayColorSpace, ScreenCaptureError, ScreenImage};

use super::{CaptureTarget, ScreenSnapshotError, ScreenSnapshotHub};

/// Модель цели: копия записывается в «показанный» кадр, если взведена, и готова сразу после кадра.
#[derive(Default)]
struct ModelTarget {
    /// Номер текущего показанного кадра (кладётся в первый байт снимка — так тест видит, какой кадр пришёл).
    frame: u8,
    armed: bool,
    ready: Option<u8>,
    /// Отказ цели на взвод (как swapchain без права копии).
    refuse: Option<ScreenCaptureError>,
}

impl ModelTarget {
    /// Один кадр потока рендера: хаб до кадра, «показ», хаб после.
    fn run_frame(&mut self, hub: &ScreenSnapshotHub) {
        hub.before_frame(self);
        self.frame += 1;
        if self.armed {
            self.armed = false;
            self.ready = Some(self.frame);
        }
        hub.after_frame(self);
    }
}

impl CaptureTarget for ModelTarget {
    fn request_capture(&mut self) -> Result<CaptureArm, ScreenCaptureError> {
        if let Some(error) = self.refuse.clone() {
            return Err(error);
        }
        if self.armed || self.ready.is_some() {
            return Ok(CaptureArm::AlreadyPending);
        }
        self.armed = true;
        Ok(CaptureArm::Armed)
    }

    fn take_capture(&mut self) -> Option<Result<ScreenImage, ScreenCaptureError>> {
        let frame = self.ready.take()?;
        Some(Ok(ScreenImage {
            width: 1,
            height: 1,
            color_space: DisplayColorSpace::Srgb,
            rgba8: vec![frame, 0, 0, 255],
        }))
    }
}

/// Ждёт, пока запрос в другом потоке встанет в очередь (номер запроса виден хабу).
fn wait_until_requested(hub: &ScreenSnapshotHub, count: u64) {
    for _ in 0..1000 {
        if hub.shared.lock().requested >= count {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("запрос не дошёл до хаба");
}

#[test]
fn a_request_gets_the_first_frame_drawn_after_it_and_frames_without_requests_copy_nothing() {
    let hub = ScreenSnapshotHub::default();
    let mut target = ModelTarget::default();
    // Кадры без запросов: копия не взводится.
    target.run_frame(&hub);
    target.run_frame(&hub);
    assert!(!target.armed && target.ready.is_none());

    let port = hub.port();
    let waiter = thread::spawn(move || port.request(Duration::from_secs(10)));
    wait_until_requested(&hub, 1);
    target.run_frame(&hub);
    let snapshot = waiter.join().unwrap().expect("снимок");
    assert_eq!(snapshot.rgba8[0], 3, "снимок — третий кадр, первый после запроса");

    // Следующий кадр без нового запроса ничего не копирует.
    target.run_frame(&hub);
    assert!(!target.armed && target.ready.is_none());
}

#[test]
fn requests_made_before_the_arm_share_one_snapshot_and_a_later_one_waits_for_the_next_frame() {
    let hub = ScreenSnapshotHub::default();
    let mut target = ModelTarget::default();
    let first = {
        let port = hub.port();
        thread::spawn(move || port.request(Duration::from_secs(10)))
    };
    let second = {
        let port = hub.port();
        thread::spawn(move || port.request(Duration::from_secs(10)))
    };
    wait_until_requested(&hub, 2);
    // Взвод под оба запроса, но кадр «ещё в работе»: копию забирают только после следующего кадра.
    hub.before_frame(&mut target);
    target.frame += 1;
    target.armed = false;
    target.ready = Some(target.frame);
    // Третий запрос пришёл ПОСЛЕ взвода: его кадр — следующий, а не этот.
    let late = {
        let port = hub.port();
        thread::spawn(move || port.request(Duration::from_secs(10)))
    };
    wait_until_requested(&hub, 3);
    hub.after_frame(&mut target);
    let first = first.join().unwrap().unwrap();
    let second = second.join().unwrap().unwrap();
    assert!(
        Arc::ptr_eq(&first, &second),
        "два ранних запроса — один и тот же снимок"
    );
    assert_eq!(first.rgba8[0], 1);
    target.run_frame(&hub);
    assert_eq!(
        late.join().unwrap().unwrap().rgba8[0],
        2,
        "поздний запрос — кадр после себя"
    );
}

#[test]
fn a_refusing_target_answers_every_waiter_at_once_without_waiting_for_frames() {
    let hub = ScreenSnapshotHub::default();
    let mut target = ModelTarget {
        refuse: Some(ScreenCaptureError::NotSupported {
            reason: "без TRANSFER_SRC".to_owned(),
        }),
        ..ModelTarget::default()
    };
    let port = hub.port();
    let waiter = thread::spawn(move || port.request(Duration::from_secs(10)));
    wait_until_requested(&hub, 1);
    hub.before_frame(&mut target);
    assert_eq!(
        waiter.join().unwrap().unwrap_err(),
        ScreenSnapshotError::Capture(ScreenCaptureError::NotSupported {
            reason: "без TRANSFER_SRC".to_owned()
        })
    );
    assert_eq!(target.frame, 0, "отказ пришёл до кадра");
}

#[test]
fn without_frames_the_request_ends_by_its_own_deadline_and_a_stopped_backend_ends_it_at_once() {
    let hub = ScreenSnapshotHub::default();
    let port = hub.port();
    let timed_out = port.request(Duration::from_millis(30)).unwrap_err();
    assert!(matches!(timed_out, ScreenSnapshotError::Timeout { waited } if waited >= Duration::from_millis(30)));

    let waiter = {
        let port = hub.port();
        thread::spawn(move || port.request(Duration::from_secs(30)))
    };
    wait_until_requested(&hub, 2);
    drop(hub);
    assert_eq!(waiter.join().unwrap().unwrap_err(), ScreenSnapshotError::BackendGone);
    assert_eq!(
        port.request(Duration::from_secs(1)).unwrap_err(),
        ScreenSnapshotError::BackendGone
    );
}

#[test]
fn a_lost_surface_drops_the_armed_copy_and_the_waiter_is_served_by_the_next_surface() {
    let hub = ScreenSnapshotHub::default();
    let port = hub.port();
    let waiter = thread::spawn(move || port.request(Duration::from_secs(10)));
    wait_until_requested(&hub, 1);
    let mut old_surface = ModelTarget::default();
    hub.before_frame(&mut old_surface);
    assert!(old_surface.armed);
    // Окно закрыли до кадра с копией: старая цель ушла вместе со взводом.
    hub.surface_detached();
    let mut new_surface = ModelTarget {
        frame: 40,
        ..ModelTarget::default()
    };
    new_surface.run_frame(&hub);
    assert_eq!(
        waiter.join().unwrap().unwrap().rgba8[0],
        41,
        "ответ — первый кадр новой поверхности"
    );
}
