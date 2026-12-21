//! Поток записи `fasticamera-journal`: единственный, кто пишет файл журнала.
//!
//! Устройство:
//! - записи приходят по двум ограниченным очередям (основная и полоса сводок шейдера), команды (`begin`/`end`/остановка) — по отдельному каналу;
//! - поток НИКОГДА не спит на самих очередях (`recv()` припарковал бы получателя, и `try_send`
//!   продюсера взял бы замок в `std::sync::mpsc`): он спит на командном канале с таймаутом
//!   `drain_interval_ms`, а очередь только опрашивает `try_recv`;
//! - перед каждой командой поток вычерпывает очередь: записи, отданные до команды, попадают в журнал;
//! - вне записи записи копятся в предыстории (в памяти), во время записи — идут в файл.

mod command;
mod counters;
mod header;
mod line_sink;
mod prehistory;
mod queues;
mod session;
mod thread;

pub(crate) use command::{BeginRequest, Command, EndRequest};
pub use header::SCHEMA_VERSION;
pub(crate) use queues::WriterQueues;
pub(crate) use thread::{QueueSlot, WriterHandle, spawn_writer};
