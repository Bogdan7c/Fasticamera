//! Каталог журналов: имя файла, создание без гонок, очистка закрытых журналов (FR19).
//!
//! Файл: `<каталог>/<имя видеофайла без расширения>.journal.jsonl`. Имя занято — суффикс `-2`, `-3`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use crate::outcome::{ClearOutcome, ClearSummary, IoStage, JournalFailure};

/// Суффикс имени файла журнала.
const JOURNAL_FILE_SUFFIX: &str = ".journal.jsonl";
/// Основа имени, когда по имени видеофайла имя не получилось.
const FALLBACK_BASE_NAME: &str = "journal";
/// Сколько суффиксов перебираем, прежде чем сдаться (защита от бесконечного цикла).
const MAX_NAME_ATTEMPTS: u32 = 10_000;

/// Каталог, где лежат журналы (`flight-recorder/` во внешней папке приложения).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalDirectory {
    path: PathBuf,
}

impl JournalDirectory {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Создаёт каталог (если его нет) и атомарно занимает свободное имя журнала для видеофайла.
    ///
    /// `create_new` занимает имя одной операцией, поэтому две записи подряд не получат один файл.
    pub(crate) fn claim_journal_file(&self, video_file_name: &str) -> Result<(File, PathBuf), JournalFailure> {
        fs::create_dir_all(&self.path).map_err(|error| io_failure(IoStage::CreateDirectory, &error))?;
        let base = journal_base_name(video_file_name);
        for attempt in 1..=MAX_NAME_ATTEMPTS {
            let path = self.path.join(journal_file_name(&base, attempt));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((file, path)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(io_failure(IoStage::CreateFile, &error)),
            }
        }
        Err(JournalFailure::Io {
            stage: IoStage::CreateFile,
            kind: ErrorKind::AlreadyExists,
        })
    }

    /// Удаляет закрытые журналы. `open_journal` — файл, который пишется прямо сейчас: его не трогаем.
    pub(crate) fn clear_closed(&self, open_journal: Option<&Path>) -> ClearOutcome {
        let entries = match fs::read_dir(&self.path) {
            Ok(entries) => entries,
            // Каталога ещё нет: журналов не было, очистка пуста, это не сбой.
            Err(error) if error.kind() == ErrorKind::NotFound => return ClearOutcome::Cleared(ClearSummary::default()),
            Err(error) => return ClearOutcome::Failed(io_failure(IoStage::ReadDirectory, &error)),
        };
        let mut summary = ClearSummary::default();
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_journal_file(&path) {
                continue;
            }
            if open_journal == Some(path.as_path()) {
                summary.kept_open_journal = true;
                continue;
            }
            let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            match fs::remove_file(&path) {
                Ok(()) => {
                    summary.removed_files += 1;
                    summary.removed_bytes += size;
                }
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "frame-journal: cannot remove journal file");
                    summary.failed_files += 1;
                }
            }
        }
        ClearOutcome::Cleared(summary)
    }
}

fn io_failure(stage: IoStage, error: &io::Error) -> JournalFailure {
    JournalFailure::Io {
        stage,
        kind: error.kind(),
    }
}

fn is_journal_file(path: &Path) -> bool {
    let is_regular = path.is_file();
    let has_suffix = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(JOURNAL_FILE_SUFFIX));
    is_regular && has_suffix
}

/// Имя видеофайла без каталога и расширения. Путь в имени отбрасывается: журнал не выйдет из своего каталога.
fn journal_base_name(video_file_name: &str) -> String {
    Path::new(video_file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty() && *stem != "." && *stem != "..")
        .unwrap_or(FALLBACK_BASE_NAME)
        .to_owned()
}

/// Имя файла по номеру попытки: первая — без суффикса, дальше `-2`, `-3`.
fn journal_file_name(base: &str, attempt: u32) -> String {
    if attempt == 1 {
        format!("{base}{JOURNAL_FILE_SUFFIX}")
    } else {
        format!("{base}-{attempt}{JOURNAL_FILE_SUFFIX}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn base_name_drops_extension_and_directories() {
        assert_eq!(journal_base_name("VID_001.mov"), "VID_001");
        assert_eq!(journal_base_name("../../etc/evil.mp4"), "evil");
        assert_eq!(journal_base_name(""), FALLBACK_BASE_NAME);
        assert_eq!(journal_base_name(".."), FALLBACK_BASE_NAME);
    }

    #[test]
    fn taken_name_gets_numeric_suffix() {
        let temp = TempDir::new("claim");
        let directory = JournalDirectory::new(temp.path().join("flight-recorder"));
        let (_first, first_path) = directory.claim_journal_file("a.mov").unwrap();
        let (_second, second_path) = directory.claim_journal_file("a.mov").unwrap();
        let (_third, third_path) = directory.claim_journal_file("a.mp4").unwrap();
        assert_eq!(first_path.file_name().unwrap(), "a.journal.jsonl");
        assert_eq!(second_path.file_name().unwrap(), "a-2.journal.jsonl");
        assert_eq!(third_path.file_name().unwrap(), "a-3.journal.jsonl");
    }

    #[test]
    fn unusable_directory_reports_the_failing_stage() {
        let temp = TempDir::new("badroot");
        let blocker = temp.path().join("file");
        fs::write(&blocker, b"x").unwrap();
        let directory = JournalDirectory::new(blocker.join("inside"));
        let failure = directory.claim_journal_file("a.mov").unwrap_err();
        assert!(
            matches!(
                failure,
                JournalFailure::Io {
                    stage: IoStage::CreateDirectory,
                    ..
                }
            ),
            "{failure:?}"
        );
    }

    #[test]
    fn clear_removes_closed_journals_only_and_names_the_numbers() {
        let temp = TempDir::new("clear");
        let directory = JournalDirectory::new(temp.path());
        fs::write(temp.path().join("old1.journal.jsonl"), b"12345").unwrap();
        fs::write(temp.path().join("old2.journal.jsonl"), b"123").unwrap();
        fs::write(temp.path().join("open.journal.jsonl"), b"live").unwrap();
        fs::write(temp.path().join("notes.txt"), b"keep").unwrap();

        let open = temp.path().join("open.journal.jsonl");
        let outcome = directory.clear_closed(Some(&open));

        assert_eq!(
            outcome,
            ClearOutcome::Cleared(ClearSummary {
                removed_files: 2,
                removed_bytes: 8,
                failed_files: 0,
                kept_open_journal: true
            })
        );
        assert!(open.exists());
        assert!(temp.path().join("notes.txt").exists());
        assert!(!temp.path().join("old1.journal.jsonl").exists());
    }

    #[test]
    fn clear_of_missing_directory_is_an_empty_success() {
        let temp = TempDir::new("clear-missing");
        let directory = JournalDirectory::new(temp.path().join("nope"));
        assert_eq!(
            directory.clear_closed(None),
            ClearOutcome::Cleared(ClearSummary::default())
        );
    }

    #[test]
    fn clear_of_unreadable_directory_is_a_failure_not_a_success() {
        let temp = TempDir::new("clear-bad");
        let blocker = temp.path().join("file");
        fs::write(&blocker, b"x").unwrap();
        let directory = JournalDirectory::new(&blocker);
        assert!(matches!(
            directory.clear_closed(None),
            ClearOutcome::Failed(JournalFailure::Io {
                stage: IoStage::ReadDirectory,
                ..
            })
        ));
    }
}
