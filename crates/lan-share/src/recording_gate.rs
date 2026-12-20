//! Заслонка «идёт съёмка» для тел файлов сцен.
//!
//! Правило ожидания принадлежит службе сцен, а не серверу: у будущих живых потоков оно другое
//! (кадр ещё не пришёл, а не «диск занят съёмкой»). Сервер знает только `SendStep::NotReady`.

use std::io;
use std::net::TcpStream;
use std::sync::Arc;

use crate::body::{BodySource, SendStep, StepBudget};
use crate::shelf::{SceneShelf, ShelfReadiness};

/// Обёртка над телом: пока полка не готова, шаг не делается и сервер ждёт.
pub(crate) struct RecordingGatedBody {
    shelf: Arc<dyn SceneShelf>,
    inner: Box<dyn BodySource>,
}

impl RecordingGatedBody {
    pub(crate) fn new(shelf: Arc<dyn SceneShelf>, inner: Box<dyn BodySource>) -> Self {
        Self { shelf, inner }
    }
}

impl BodySource for RecordingGatedBody {
    fn send_step(&mut self, out: &mut TcpStream, budget: StepBudget) -> io::Result<SendStep> {
        // Заслонку проверяем перед КАЖДЫМ шагом: съёмка могла начаться посреди передачи файла.
        match self.shelf.readiness() {
            ShelfReadiness::WaitingForRecording => Ok(SendStep::NotReady),
            ShelfReadiness::Ready => self.inner.send_step(out, budget),
        }
    }
}
