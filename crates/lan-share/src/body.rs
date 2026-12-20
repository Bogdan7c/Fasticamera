//! Источники тела ответа: шов, через который сервер отдаёт байты, не зная, откуда они берутся.
//!
//! Файл (через `sendfile`), память, а в будущем и живой поток кадров — всё это `BodySource`.
//! Сервер сам решает, когда звать следующий шаг (проверяет остановку, считает байты, ждёт
//! «пока нечего слать»), а источник отвечает только за то, что отправить в этом шаге.

use std::io::{self, Write};
use std::net::TcpStream;

/// Сколько байт источнику разрешено отправить за один шаг (из `LanShareConfig::send_step_bytes`).
///
/// Предел задаёт сервер, а не источник: так время между проверками остановки одинаково для всех служб.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepBudget(u64);

impl StepBudget {
    /// Бюджет шага в байтах.
    pub const fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    /// Сколько байт можно отправить за шаг.
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

/// Итог одного шага источника.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStep {
    /// Отправлено столько-то байт тела; зовите ещё.
    Sent(u64),
    /// Сейчас отправлять нечего (идёт съёмка, нет нового кадра), но соединение живо: ждите и зовите снова.
    NotReady,
    /// Тело закончилось.
    Finished,
}

/// Источник тела ответа.
pub trait BodySource: Send {
    /// Один ограниченный шаг: отправить в `out` не больше `budget` байт.
    ///
    /// Между шагами сервер проверяет остановку и считает байты. Источник не должен блокироваться
    /// дольше одной записи в сокет: на сокете стоит срок молчания, а остановка закрывает его снаружи.
    fn send_step(&mut self, out: &mut TcpStream, budget: StepBudget) -> io::Result<SendStep>;
}

/// Тело из памяти (JSON-ответы, тексты ошибок).
#[derive(Debug)]
pub struct MemoryBody {
    bytes: Vec<u8>,
    sent: usize,
}

impl MemoryBody {
    /// Тело из готовых байтов.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, sent: 0 }
    }

    /// Пустое тело.
    pub fn empty() -> Self {
        Self::new(Vec::new())
    }

    /// Длина тела в байтах.
    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Пусто ли тело.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl BodySource for MemoryBody {
    fn send_step(&mut self, out: &mut TcpStream, budget: StepBudget) -> io::Result<SendStep> {
        let remaining = &self.bytes[self.sent..];
        if remaining.is_empty() {
            return Ok(SendStep::Finished);
        }
        let step_limit = usize::try_from(budget.bytes()).unwrap_or(usize::MAX);
        let chunk = &remaining[..remaining.len().min(step_limit)];
        // Одна запись, а не write_all: частичную запись считаем честно, остальное уйдёт следующим шагом.
        let written = out.write(chunk)?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "сокет принял ноль байт"));
        }
        self.sent += written;
        Ok(SendStep::Sent(written as u64))
    }
}
