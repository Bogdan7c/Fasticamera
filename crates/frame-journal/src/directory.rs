//! Каталог журналов: имя файла, создание без гонок, очистка закрытых журналов (FR19).
//!
//! Файл видео: `<каталог>/<имя видеофайла без расширения>.journal.jsonl`. Имя занято — суффикс `-2`, `-3`.
//! Файл сцены: `<каталог сцены>/<номер сцены>.journal.jsonl`, имя точное, без суффиксов ([`JournalPlacement`]).

use std::ffi::OsStr;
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

/// Где лежит файл журнала этой записи (решается один раз, в запросе начала записи).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JournalPlacement {
    /// В каталоге журналов службы, имя — от имени видеофайла; занятое имя получает суффикс (как всегда).
    FlightRecorderDirectory { video_file_name: String },
    /// В заданном каталоге под точным именем `<file_stem>.journal.jsonl` (сцена, E85). Занятое имя — отказ: суффикс
    /// сломал бы связь журнала с манифестом сцены. Каталог должен существовать: его создаёт владелец сцены.
    Directory { directory: PathBuf, file_stem: String },
}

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

    /// Занимает файл журнала там, где велит `placement`. Каталог сцены этот вызов не создаёт и очисткой журналов
    /// ([`Self::clear_closed`]) не видится: очистка смотрит только в каталог службы.
    pub(crate) fn claim(&self, placement: &JournalPlacement) -> Result<(File, PathBuf), JournalFailure> {
        match placement {
            JournalPlacement::FlightRecorderDirectory { video_file_name } => self.claim_journal_file(video_file_name),
            JournalPlacement::Directory { directory, file_stem } => claim_exact_journal_file(directory, file_stem),
        }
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

/// Атомарно занимает `<directory>/<file_stem>.journal.jsonl`. Основа имени не может быть путём: журнал не выйдет из
/// своего каталога. Занятое имя и отсутствие каталога — разные отказы (`AlreadyExists` и `NotFound`).
fn claim_exact_journal_file(directory: &Path, file_stem: &str) -> Result<(File, PathBuf), JournalFailure> {
    if !is_plain_file_stem(file_stem) {
        return Err(JournalFailure::Io {
            stage: IoStage::CreateFile,
            kind: ErrorKind::InvalidInput,
        });
    }
    let path = directory.join(journal_file_name(file_stem, 1));
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => Ok((file, path)),
        Err(error) => Err(io_failure(IoStage::CreateFile, &error)),
    }
}

/// Основа имени без каталогов и без `.`/`..`: ровно одно имя файла.
fn is_plain_file_stem(file_stem: &str) -> bool {
    !file_stem.is_empty()
        && file_stem != "."
        && file_stem != ".."
        && Path::new(file_stem).file_name() == Some(OsStr::new(file_stem))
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

    #[test]
    fn exact_placement_takes_the_exact_name_in_the_given_directory() {
        let temp = TempDir::new("exact");
        let scene_directory = temp.path().join("scene-1");
        fs::create_dir(&scene_directory).unwrap();
        // Каталог службы — другой: файл сцены в него не попадает.
        let service_directory = JournalDirectory::new(temp.path().join("flight-recorder"));
        let placement = JournalPlacement::Directory {
            directory: scene_directory.clone(),
            file_stem: "scene-1".to_owned(),
        };

        let (_file, path) = service_directory.claim(&placement).unwrap();

        assert_eq!(path, scene_directory.join("scene-1.journal.jsonl"));
        assert!(path.exists());
        assert!(
            !temp.path().join("flight-recorder").exists(),
            "каталог службы не создаётся"
        );
    }

    #[test]
    fn exact_placement_refuses_a_taken_name_instead_of_adding_a_suffix() {
        let temp = TempDir::new("exact-taken");
        let placement = JournalPlacement::Directory {
            directory: temp.path().to_path_buf(),
            file_stem: "scene-1".to_owned(),
        };
        let service_directory = JournalDirectory::new(temp.path().join("flight-recorder"));
        service_directory.claim(&placement).unwrap();

        let failure = service_directory.claim(&placement).unwrap_err();

        assert_eq!(
            failure,
            JournalFailure::Io {
                stage: IoStage::CreateFile,
                kind: ErrorKind::AlreadyExists
            }
        );
        assert_eq!(
            fs::read_dir(temp.path()).unwrap().count(),
            1,
            "второго файла с суффиксом нет"
        );
    }

    #[test]
    fn exact_placement_does_not_create_a_missing_scene_directory() {
        let temp = TempDir::new("exact-missing");
        let missing = temp.path().join("no-such-scene");
        let placement = JournalPlacement::Directory {
            directory: missing.clone(),
            file_stem: "s".to_owned(),
        };

        let failure = JournalDirectory::new(temp.path()).claim(&placement).unwrap_err();

        assert_eq!(
            failure,
            JournalFailure::Io {
                stage: IoStage::CreateFile,
                kind: ErrorKind::NotFound
            }
        );
        assert!(!missing.exists(), "каталог сцены создаёт её владелец, не журнал");
    }

    #[test]
    fn exact_placement_refuses_a_stem_that_is_a_path() {
        let temp = TempDir::new("exact-path");
        for bad_stem in ["", ".", "..", "a/b", "../escape", "/abs"] {
            let placement = JournalPlacement::Directory {
                directory: temp.path().to_path_buf(),
                file_stem: bad_stem.to_owned(),
            };
            let failure = JournalDirectory::new(temp.path()).claim(&placement).unwrap_err();
            assert_eq!(
                failure,
                JournalFailure::Io {
                    stage: IoStage::CreateFile,
                    kind: ErrorKind::InvalidInput
                },
                "{bad_stem:?}"
            );
        }
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0, "ничего не создано");
    }

    #[test]
    fn video_placement_keeps_the_suffix_rule() {
        let temp = TempDir::new("video-placement");
        let directory = JournalDirectory::new(temp.path());
        let placement = JournalPlacement::FlightRecorderDirectory {
            video_file_name: "a.mov".to_owned(),
        };
        let (_first, first_path) = directory.claim(&placement).unwrap();
        let (_second, second_path) = directory.claim(&placement).unwrap();
        assert_eq!(first_path.file_name().unwrap(), "a.journal.jsonl");
        assert_eq!(second_path.file_name().unwrap(), "a-2.journal.jsonl");
    }
}
