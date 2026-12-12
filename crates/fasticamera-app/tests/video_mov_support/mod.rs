//! Опора сквозного теста «видеоцепочка на GPU → кодер → `.mov` → журнал → инструмент на ПК»
//! (`video_gpu_mov_end_to_end.rs`): настоящий HEVC, подставная сессия кодера, журнал и запуск инструмента.

#![allow(dead_code, reason = "каждый сценарий берёт своё подмножество помощников")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сигнализирует о провале"
)]

pub mod hevc;
pub mod journal;
pub mod session;
pub mod slow_writer;
pub mod stand;
pub mod tool;
