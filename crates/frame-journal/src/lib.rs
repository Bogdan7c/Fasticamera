#![deny(unsafe_code)]
//! `frame-journal` — «чёрный ящик» камеры: журнал кадров и событий в файл JSONL (схема v2: записи видео и сцены).
//!
//! Роль: `platform_neutral`, лист графа. Все системы камеры знают только [`JournalSink`]; кто и как пишет
//! файл, знает только этот crate.
//!
//! Карта модулей (кто чем владеет):
//! - [`record`] — словарь записей (видео — как в схеме v1, события сцены добавлены в схеме v2);
//!   вид `battery_current` (ток в мкА со знаком вендора, напряжение, температура, зарядка и питание, раз в секунду, пока журнал
//!   включён) — отдельный вид основы, не `power_sample`; новые виды схему не меняют (остаётся 2);
//! - [`sink`] — приёмник: атомарная проверка флага, `try_send`, учёт потерь (основная очередь, полоса сводок,
//!   полоса слоя `stabilization`, полоса `processing` слоёв `denoise` и `processing_zoom` и полоса `three_a` слоёв
//!   `exposure`, `white` и `focus`);
//! - [`summary`] — сводка шейдера: сетка зон, запись фиксированного размера, строка `shader_summary`;
//! - [`service`] — жизнь журнала: тумблер, слои, поток записи, начало и конец записи;
//! - `writer` — поток `fasticamera-journal`, файл, предыстория, итог;
//! - [`directory`] — имя и место файла (каталог журналов или каталог сцены) и очистка журналов;
//! - `file_epoch` — номер файла журнала: продюсер замечает «начался новый файл» и повторяет своё состояние;
//! - [`layer`] — слои (продуктовые слои: «Обработка и зум», «Скорость и кодер», «Stabilization & Gyro», «Denoise & Motion»,
//!   «Exposure», «White Balance», «Focus»);
//! - [`config`] — значения по умолчанию и проверка;
//! - `clock` — единственный `unsafe`: чтение `CLOCK_BOOTTIME`.
//!
//! Инварианты: камера журнал не ждёт (ни замка, ни аллокации на пути записи); журнал только наблюдает;
//! потерянная запись посчитана и видна в файле.

mod attribution;
#[expect(
    unsafe_code,
    reason = "единственное место crate-а, где читаются часы CLOCK_BOOTTIME через libc"
)]
mod clock;
pub mod config;
pub mod directory;
mod file_epoch;
pub mod input_reader;
pub mod layer;
mod loss;
pub mod measured;
mod ordinal;
mod outcome;
pub mod record;
mod recording;
mod run_journal;
pub mod service;
pub mod sink;
pub mod summary;
mod writer;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

pub use attribution::RecordOrigin;
pub use clock::{JournalClock, boottime_ns};
pub use config::{
    ConfigError, DEFAULT_PROCESSING_QUEUE_CAPACITY, DEFAULT_STABILIZATION_QUEUE_CAPACITY, DEFAULT_SUMMARY_GRID_SIDE,
    DEFAULT_THREE_A_QUEUE_CAPACITY, JournalConfig, MAX_SUMMARY_GRID_SIDE,
};
pub use directory::JournalDirectory;
pub use file_epoch::JournalFileEpoch;
pub use layer::{JournalDesired, JournalLayer, LayerSet, UnknownLayer, WarpGridDetail};
pub use ordinal::JournalOrdinal;
pub use outcome::{BeginOutcome, ClearOutcome, ClearSummary, EndOutcome, IoStage, JournalFailure, RecordingSummary};
pub use recording::{
    AppInfo, DeviceInfo, PerformanceHintMode, PowerAtStart, RecordingJournalEnd, RecordingJournalStart, RecordingMode,
    SceneJournalStart, SettingsSnapshot, SimulatorRun, VideoInfo,
};
pub use run_journal::{NotAJournalPath, RunCloseOutcome, RunJournalPath, RunJournalStart, RunOpenOutcome};
pub use service::JournalService;
pub use sink::JournalSink;
pub use summary::{
    JournalSummaryGrid, MAX_SUMMARY_FIELDS, MAX_SUMMARY_WORDS, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey,
    SummaryGridError, SummaryGridSide, SummaryShape, SummaryShapeError, SummaryUnit,
};
/// Версия схемы файла журнала, которую пишет эта сборка (в заголовке `schema`); её приложение кладёт в версии сцены.
pub use writer::SCHEMA_VERSION as JOURNAL_SCHEMA_VERSION;
