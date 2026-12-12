//! Исходы управляющих вызовов журнала. Каждый исход — своё значение: «выключен», «уже пишется» и
//! «сбой» не сливаются в один `bool` (правило 6 архитектуры).

use std::io::ErrorKind;
use std::path::PathBuf;

/// Этап работы с файлом, на котором произошёл сбой ввода-вывода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoStage {
    /// Создание каталога журналов.
    CreateDirectory,
    /// Создание файла журнала.
    CreateFile,
    /// Запись заголовка и предыстории.
    WriteHeader,
    /// Запись итога и закрытие файла.
    WriteFooter,
    /// Чтение каталога при очистке.
    ReadDirectory,
}

/// Причина, по которой журнал не смог выполнить команду. Камеру это не роняет: сбой журнала — это исход, а не паника.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JournalFailure {
    /// Поток записи не ответил за срок `command_timeout_ms`.
    #[error("journal writer did not answer in time")]
    Timeout,
    /// Потока записи нет (не удалось его запустить или он остановился).
    #[error("journal writer thread is not running")]
    WriterUnavailable,
    /// Сбой ввода-вывода.
    #[error("journal I/O failure at {stage:?}: {kind:?}")]
    Io { stage: IoStage, kind: ErrorKind },
}

/// Исход `begin_recording`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginOutcome {
    /// Файл открыт, заголовок и предыстория записаны на диск.
    Started { path: PathBuf },
    /// Журнал выключен: ни потока, ни файла.
    Off,
    /// Запись уже идёт: второй `begin_recording` ничего не меняет.
    AlreadyRecording,
    /// Файл открыть не удалось; запись видео продолжается без журнала.
    Failed(JournalFailure),
}

/// Что записано в журнал за запись.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSummary {
    /// Путь закрытого файла журнала.
    pub path: PathBuf,
    /// Сколько строк записей (без заголовка и итога) записано в файл.
    pub records_written: u64,
    /// Сколько записей потеряно за запись (то же число стоит в `footer.records_lost`).
    pub records_lost: u64,
    /// Сколько записей из `records_written` пришло из предыстории.
    pub prehistory_records: u64,
    /// Запись в файл упала посреди работы: часть записей потеряна, итога в файле может не быть.
    pub write_failed: bool,
}

/// Исход `end_recording`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndOutcome {
    /// Итог записан, файл закрыт.
    Finished(RecordingSummary),
    /// Записи не было.
    NotRecording,
    /// Поток записи не подтвердил окончание; запись считается законченной, файл остаётся как есть.
    Failed(JournalFailure),
}

/// Числа очистки каталога журналов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearSummary {
    /// Сколько закрытых журналов удалено.
    pub removed_files: u64,
    /// Сколько байт освобождено.
    pub removed_bytes: u64,
    /// Сколько журналов удалить не удалось (остаются на диске).
    pub failed_files: u64,
    /// Журнал, который пишется прямо сейчас, остался нетронутым.
    pub kept_open_journal: bool,
}

/// Исход `clear_journals`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClearOutcome {
    /// Очистка прошла (в том числе «каталога ещё нет»: удалять нечего).
    Cleared(ClearSummary),
    /// Каталог не читается: ничего не удалено.
    Failed(JournalFailure),
}
