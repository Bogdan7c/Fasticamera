//! Подача кадров сцены: список кадров, позиция, пул буферов, чтение с диска, освобождение по fence и поток подачи.
//!
//! * [`playlist`] и [`director`] — чистые: что играть и что дальше;
//! * [`pool`], `reader`, `reaper`, `frame` — память кадра и её круг;
//! * `feeder` (сроки кадров — `feeder_timing`), `session` — поток подачи одной сессии камеры;
//! * [`transport`] — управление воспроизведением для панели.

pub mod director;
pub(crate) mod feeder;
mod feeder_report;
mod feeder_roles;
mod feeder_steps;
mod feeder_streams;
#[cfg(test)]
mod feeder_tests;
mod feeder_timing;
mod frame;
mod lag;
mod pace;
pub mod playlist;
pub mod pool;
mod reader;
pub(crate) mod reaper;
pub(crate) mod session;
pub(crate) mod stage;
pub mod transport;
