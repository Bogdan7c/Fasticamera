#![deny(unsafe_code)]
//! `frame-journal` — «чёрный ящик» камеры: журнал кадров и событий в файл JSONL (схема v1).
//!
//! Роль: `platform_neutral`, лист графа. Все системы камеры знают только [`JournalSink`]; кто и как пишет
//! файл, знает только этот crate.
//!
//! Карта модулей (кто чем владеет):
//! - [`record`] — словарь записей схемы v1 (заморожен);
//! - [`sink`] — приёмник: атомарная проверка флага, `try_send`, учёт потерь (основная очередь, полоса сводок и
//!   полоса слоя `stabilization`);
//! - [`summary`] — сводка шейдера: сетка зон, запись фиксированного размера, строка `shader_summary`;
//! - [`service`] — жизнь журнала: тумблер, слои, поток записи, начало и конец записи;
//! - `writer` — поток `fasticamera-journal`, файл, предыстория, итог;
//! - [`directory`] — имя файла и очистка журналов;
//! - [`layer`] — слои (продуктовые слои: «Обработка и зум», «Скорость и кодер», «Stabilization & Gyro»);
//! - [`config`] — значения по умолчанию и проверка;
//! - `clock` — единственный `unsafe`: чтение `CLOCK_BOOTTIME`.
//!
//! Инварианты: камера журнал не ждёт (ни замка, ни аллокации на пути записи); журнал только наблюдает;
//! потерянная запись посчитана и видна в файле.

#[expect(
    unsafe_code,
    reason = "единственное место crate-а, где читаются часы CLOCK_BOOTTIME через libc"
)]
mod clock;
pub mod config;
pub mod directory;
pub mod layer;
mod outcome;
pub mod record;
mod recording;
pub mod service;
pub mod sink;
pub mod summary;
mod writer;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

pub use clock::boottime_ns;
pub use config::{
    ConfigError, DEFAULT_STABILIZATION_QUEUE_CAPACITY, DEFAULT_SUMMARY_GRID_SIDE, JournalConfig, MAX_SUMMARY_GRID_SIDE,
};
pub use directory::JournalDirectory;
pub use layer::{JournalDesired, JournalLayer, LayerSet, UnknownLayer, WarpGridDetail};
pub use outcome::{BeginOutcome, ClearOutcome, ClearSummary, EndOutcome, IoStage, JournalFailure, RecordingSummary};
pub use recording::{
    AppInfo, DeviceInfo, PerformanceHintMode, PowerAtStart, RecordingJournalEnd, RecordingJournalStart, RecordingMode,
    SettingsSnapshot, VideoInfo,
};
pub use service::JournalService;
pub use sink::JournalSink;
pub use summary::{
    JournalSummaryGrid, MAX_SUMMARY_FIELDS, MAX_SUMMARY_WORDS, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey,
    SummaryGridError, SummaryGridSide, SummaryShape, SummaryShapeError, SummaryUnit,
};
