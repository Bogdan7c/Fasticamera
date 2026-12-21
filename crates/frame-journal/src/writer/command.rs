//! Управляющие команды потоку записи. Идут отдельным каналом, не через очередь записей.

use std::path::PathBuf;
use std::sync::mpsc::SyncSender;

use crate::layer::{LayerSet, WarpGridDetail};
use crate::outcome::{JournalFailure, RecordingSummary};
use crate::recording::{JournalStartDetails, SimulatorRun};
use crate::summary::JournalSummaryGrid;

/// Команда потоку записи. Перед выполнением любой команды поток вычерпывает очередь записей: всё, что
/// отдано до команды, попадает в журнал.
pub(crate) enum Command {
    /// Открыть файл, записать заголовок и предысторию, подтвердить ответом.
    Begin(Box<BeginRequest>),
    /// Дочерпать очередь, записать итог, закрыть файл, подтвердить ответом.
    End(EndRequest),
    /// Остановить поток. Открытый файл сбрасывается на диск, но итог не пишется (оборванный журнал).
    Shutdown,
}

pub(crate) struct BeginRequest {
    pub start: JournalStartDetails,
    /// Ревизия сборки приложения (`header.app.revision`); нет — приложение собрано без неё.
    pub build_revision: Option<String>,
    /// Прогон симулятора (`header.simulator`); нет — обычный запуск.
    pub simulator: Option<SimulatorRun>,
    pub layers: LayerSet,
    /// Сетка зон сводок, зафиксированная на эту запись (идёт в заголовок).
    pub summary_grid: JournalSummaryGrid,
    /// Подробность сетки искажения стабилизатора, зафиксированная на эту запись (FR30, идёт в заголовок).
    pub warp_grid: WarpGridDetail,
    /// Момент вызова `begin_recording`, нс BOOTTIME: граница предыстории.
    pub started_ns: u64,
    pub started_unix_ms: Option<u64>,
    pub reply: SyncSender<Result<PathBuf, JournalFailure>>,
}

pub(crate) struct EndRequest {
    pub ended_ns: u64,
    pub reply: SyncSender<Result<RecordingSummary, JournalFailure>>,
}
