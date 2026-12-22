//! Журнал прогона (`sim-10`, ПК): один файл по пути, который назвал инструмент, на весь прогон — вместо имени по дате.
//!
//! # Два способа открыть
//! * **сразу** — прогон без видео (фото): журнал с заголовком `mode = "run"` пишется до [`crate::JournalService::close_run_journal`];
//! * **местом для записи видео** — прогон с записью: файл открывает сама запись видео (заголовок `mode = "video"`, пакеты
//!   и итог как у телефона), только по названному пути. Второго журнала нет.
//!
//! Пока прогон держит журнал, желаемое состояние из настроек не применяется, а запоминается и вступает в силу после.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::outcome::{EndOutcome, JournalFailure};
use crate::record::ThermalLevel;
use crate::recording::{AppInfo, DeviceInfo, PerformanceHintMode, PowerAtStart, SettingsSnapshot};

/// Расширение файла журнала: путь прогона обязан кончаться им, чтобы читатели и очистка узнавали журнал.
const JOURNAL_SUFFIX: &str = ".journal.jsonl";

/// Точное место файла журнала прогона.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunJournalPath {
    pub(crate) directory: PathBuf,
    pub(crate) file_stem: String,
}

/// Путь не годится под журнал.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a run journal path must be <directory>/<name>.journal.jsonl, got {path}")]
pub struct NotAJournalPath {
    pub path: PathBuf,
}

impl RunJournalPath {
    /// Разбирает путь вида `<каталог>/<имя>.journal.jsonl`. Каталог должен существовать к моменту открытия.
    ///
    /// # Errors
    /// [`NotAJournalPath`]: нет каталога в пути, имя не кончается `.journal.jsonl` или пустое.
    pub fn from_file_path(path: &Path) -> Result<Self, NotAJournalPath> {
        let refused = || NotAJournalPath { path: path.to_owned() };
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(refused)?;
        let file_stem = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_suffix(JOURNAL_SUFFIX))
            .filter(|stem| !stem.is_empty())
            .ok_or_else(refused)?;
        Ok(Self {
            directory: directory.to_owned(),
            file_stem: file_stem.to_owned(),
        })
    }

    /// Полный путь файла.
    pub fn file_path(&self) -> PathBuf {
        self.directory.join(format!("{}{JOURNAL_SUFFIX}", self.file_stem))
    }
}

/// Что попадает в заголовок журнала прогона без видео.
#[derive(Debug, Clone, PartialEq)]
pub struct RunJournalStart {
    pub app: AppInfo,
    pub device: DeviceInfo,
    pub settings: SettingsSnapshot,
    pub thermal_at_start: Option<ThermalLevel>,
    pub power_at_start: Option<PowerAtStart>,
    pub performance_hint: Option<PerformanceHintMode>,
}

/// Исход открытия журнала прогона.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOpenOutcome {
    /// Файл открыт и пишется.
    Opened { path: PathBuf },
    /// Место обещано ближайшей записи видео; файла ещё нет.
    Reserved { path: PathBuf },
    /// Уже есть прогон или идёт запись: ничего не изменилось.
    Busy,
    /// Открыть не удалось; желаемое состояние возвращено прежнее.
    Failed(JournalFailure),
}

/// Исход закрытия журнала прогона.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunCloseOutcome {
    /// Прогон журнал не открывал.
    NoRun,
    /// Файл прогона ещё пишет запись видео: сначала её надо остановить. Ничего не изменилось.
    VideoStillRecording,
    /// Место было обещано записи видео, но записи не случилось: файла нет.
    NeverWritten,
    /// Файл закрыт (прогоном или кончившейся записью видео).
    Closed(EndOutcome),
}
