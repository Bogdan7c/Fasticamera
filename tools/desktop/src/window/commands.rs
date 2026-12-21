//! Очередь команд окну с потока сокета на цикл событий winit.
//!
//! Окном управляет только поток цикла событий, а команды сокета приходят с других потоков. Пользовательское
//! событие цикла занято eframe (`eframe::UserEvent`), поэтому команды идут через очередь, которую цикл разбирает
//! в `about_to_wait`. Команда ждёт ответа цикла (не дольше [`ANSWER_TIMEOUT`]): `window-size`, `background` и
//! `foreground` возвращаются, когда цикл запрос исполнил.
//!
//! Очередь одна на все виды запросов: [`PendingRequest`] — перечисление, у каждого вида свой тип ответа, поэтому
//! перепутать ответ одного запроса с ответом другого нельзя.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use super::camera_window::CameraWindow;
use crate::agent_socket::executor::{WindowControl, WindowControlError};
use crate::agent_socket::protocol::{ScreenOutcome, ScreenSide, WindowSizeRequest};

/// Сколько сокет ждёт ответа цикла окна. Цикл просыпается не реже [`super::app::LOOP_WAKE_INTERVAL`]; запас
/// покрывает долгий кадр панели и ожидание ухода поверхности при `background`
/// ([`super::camera_window::MINIMIZE_RELEASE_TIMEOUT`]).
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// Запрос к окну, ждущий цикла событий.
pub enum PendingRequest {
    /// Принять размер.
    Resize {
        /// Какой размер просят.
        request: WindowSizeRequest,
        /// Куда ответить сокету.
        answer: SyncSender<Result<WindowSizeRequest, WindowControlError>>,
    },
    /// Увести экран в фон или вернуть.
    MoveScreen {
        /// Где экран должен оказаться.
        side: ScreenSide,
        /// Куда ответить сокету.
        answer: SyncSender<Result<ScreenOutcome, WindowControlError>>,
    },
}

impl PendingRequest {
    /// Исполняет запрос над окном камеры и отвечает сокету. Вызывается на потоке цикла событий.
    pub fn run(self, camera: &mut CameraWindow) {
        match self {
            Self::Resize { request, answer } => reply(&answer, camera.request_size(request)),
            Self::MoveScreen { side, answer } => reply(&answer, camera.move_screen(side)),
        }
    }

    /// Отвечает отказом: окна нет (ещё не создано или уже закрыто).
    pub fn refuse(self, error: WindowControlError) {
        match self {
            Self::Resize { answer, .. } => reply(&answer, Err(error)),
            Self::MoveScreen { answer, .. } => reply(&answer, Err(error)),
        }
    }
}

/// Отвечает сокету. Сокет мог уйти по сроку: тогда ответ никому не нужен, и это не ошибка.
fn reply<Answer>(channel: &SyncSender<Result<Answer, WindowControlError>>, result: Result<Answer, WindowControlError>) {
    let _socket_gave_up = channel.send(result);
}

/// Очередь запросов к окну.
#[derive(Default)]
pub struct WindowCommandQueue {
    pending: Mutex<VecDeque<PendingRequest>>,
}

impl WindowCommandQueue {
    /// Забирает накопленные запросы (их разбирает цикл событий).
    pub fn take_pending(&self) -> Vec<PendingRequest> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Ставит запрос в очередь и ждёт ответа цикла. `make` строит запрос вокруг канала ответа.
    fn ask<Answer>(
        &self,
        make: impl FnOnce(SyncSender<Result<Answer, WindowControlError>>) -> PendingRequest,
    ) -> Result<Answer, WindowControlError> {
        let (answer, wait_for_answer): (_, Receiver<_>) = sync_channel(1);
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(make(answer));
        wait_for_answer
            .recv_timeout(ANSWER_TIMEOUT)
            .unwrap_or(Err(WindowControlError::NoAnswer))
    }
}

impl WindowControl for WindowCommandQueue {
    fn resize_window(&self, request: WindowSizeRequest) -> Result<WindowSizeRequest, WindowControlError> {
        self.ask(|answer| PendingRequest::Resize { request, answer })
    }

    fn move_screen(&self, side: ScreenSide) -> Result<ScreenOutcome, WindowControlError> {
        self.ask(|answer| PendingRequest::MoveScreen { side, answer })
    }
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
