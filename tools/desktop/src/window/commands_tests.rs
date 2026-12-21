//! Проверки очереди команд окну: запросы доходят до цикла, ответы возвращаются сокету своего вида.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::agent_socket::protocol::ScreenTransition;

/// «Цикл событий»: в отдельном потоке разбирает очередь и отвечает отказом (окна для настоящего ответа нет).
fn spawn_refusing_loop(
    queue: &Arc<WindowCommandQueue>,
    expected_requests: usize,
) -> thread::JoinHandle<Vec<&'static str>> {
    let queue = Arc::clone(queue);
    thread::spawn(move || {
        let mut kinds = Vec::new();
        let started = Instant::now();
        while kinds.len() < expected_requests && started.elapsed() < Duration::from_secs(4) {
            for request in queue.take_pending() {
                kinds.push(match &request {
                    PendingRequest::Resize { .. } => "resize",
                    PendingRequest::MoveScreen { .. } => "move_screen",
                });
                request.refuse(WindowControlError::WindowNotReady);
            }
            thread::sleep(Duration::from_millis(5));
        }
        kinds
    })
}

#[test]
fn both_request_kinds_reach_the_loop_through_one_queue_and_get_their_own_answers() {
    let queue = Arc::new(WindowCommandQueue::default());
    let event_loop = spawn_refusing_loop(&queue, 2);

    let resize = queue.resize_window(WindowSizeRequest {
        width_px: 300,
        height_px: 700,
    });
    let background = queue.move_screen(ScreenSide::Background);

    assert_eq!(resize, Err(WindowControlError::WindowNotReady));
    assert_eq!(background, Err(WindowControlError::WindowNotReady));
    assert_eq!(event_loop.join().unwrap(), ["resize", "move_screen"]);
}

#[test]
fn nothing_is_pending_after_the_loop_took_the_requests() {
    let queue = Arc::new(WindowCommandQueue::default());
    let event_loop = spawn_refusing_loop(&queue, 1);
    let _ = queue.move_screen(ScreenSide::Foreground);
    event_loop.join().unwrap();
    assert!(queue.take_pending().is_empty());
}

#[test]
fn a_socket_that_gave_up_does_not_break_the_loop_answer() {
    // Сокет ушёл по сроку (приёмник ответа закрыт): ответ циклу не помеха, паники и ошибки нет.
    let (answer, gone) = sync_channel(1);
    drop(gone);
    let request = PendingRequest::MoveScreen {
        side: ScreenSide::Background,
        answer,
    };
    request.refuse(WindowControlError::WindowNotReady);
}

#[test]
fn answers_are_delivered_with_the_transition_they_carry() {
    let (answer, receive) = sync_channel(1);
    reply(
        &answer,
        Ok(ScreenOutcome {
            side: ScreenSide::Background,
            transition: ScreenTransition::AlreadyThere,
        }),
    );
    let outcome = receive.recv().unwrap().unwrap();
    assert_eq!(outcome.side, ScreenSide::Background);
    assert_eq!(outcome.transition, ScreenTransition::AlreadyThere);
}
