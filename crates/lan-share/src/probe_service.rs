//! Проба скорости: бесконечный поток из памяти тем же сервером.
//!
//! `GET /v1/probe` отдаёт байты, пока клиент не уйдёт: ПК меряет потолок канала тем же путём,
//! каким потом пойдут сцены. Это же образец службы с телом без длины: так будет выглядеть и
//! живой поток (разница лишь в источнике байтов).

use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::Arc;

use crate::body::{BodySource, SendStep, StepBudget};
use crate::error_code::ErrorCode;
use crate::reply::{BodyLength, Reply};
use crate::request::{Method, Request};
use crate::service::LanService;
use crate::status::Status;

/// Размер блока пробы по умолчанию: заметно больше одного сегмента TCP, мало для памяти телефона.
pub const DEFAULT_PROBE_BLOCK_BYTES: usize = 256 * 1024;

/// Служба пробы скорости.
pub struct ThroughputProbeService {
    block: Arc<[u8]>,
}

impl ThroughputProbeService {
    /// Проба с блоком по умолчанию.
    pub fn new() -> Self {
        Self::with_block_bytes(DEFAULT_PROBE_BLOCK_BYTES)
    }

    /// Проба с блоком заданного размера (не меньше одного байта).
    pub fn with_block_bytes(block_bytes: usize) -> Self {
        Self {
            block: pseudo_random_block(block_bytes.max(1)).into(),
        }
    }
}

impl Default for ThroughputProbeService {
    fn default() -> Self {
        Self::new()
    }
}

impl LanService for ThroughputProbeService {
    fn respond(&self, request: &Request) -> Option<Reply> {
        if request.segments() != ["v1", "probe"] {
            return None;
        }
        if request.method() != &Method::Get {
            return Some(
                Reply::error(ErrorCode::MethodNotAllowed, "для этого пути метод не поддерживается")
                    .with_header("Allow", "GET"),
            );
        }
        let body = ProbeBody {
            block: Arc::clone(&self.block),
            offset: 0,
        };
        Some(
            Reply::new(Status::Ok, BodyLength::Unknown, Box::new(body))
                .with_header("Content-Type", "application/octet-stream")
                .with_header("Cache-Control", "no-store"),
        )
    }
}

/// Бесконечное тело: один и тот же блок по кругу.
struct ProbeBody {
    block: Arc<[u8]>,
    offset: usize,
}

impl BodySource for ProbeBody {
    fn send_step(&mut self, out: &mut TcpStream, budget: StepBudget) -> io::Result<SendStep> {
        let rest = &self.block[self.offset..];
        let step_limit = usize::try_from(budget.bytes()).unwrap_or(usize::MAX);
        let chunk = &rest[..rest.len().min(step_limit)];
        // Одна запись на шаг: сколько принял сокет, столько и засчитано.
        let written = out.write(chunk)?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "сокет принял ноль байт"));
        }
        self.offset = (self.offset + written) % self.block.len();
        Ok(SendStep::Sent(written as u64))
    }
}

/// Псевдослучайный блок: не сжимается, если по дороге окажется сжимающее звено.
fn pseudo_random_block(length: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..length)
        .map(|_| {
            // xorshift64: дёшево и без зависимостей; криптостойкость здесь не нужна.
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_deterministic_non_constant_and_of_requested_size() {
        let first = pseudo_random_block(1000);
        let second = pseudo_random_block(1000);
        assert_eq!(first.len(), 1000);
        assert_eq!(first, second);
        assert!(
            first.iter().any(|byte| *byte != first[0]),
            "блок не должен быть однобайтовым"
        );
    }
}
