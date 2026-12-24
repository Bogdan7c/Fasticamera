//! Хранилище снимков ПК — НАСТОЯЩИЙ файловый склад (не заглушка): снимки лежат в каталоге
//! снимков настольной сборки (`DesktopDirectories::photos_dir`).
//!
//! Модель `PendingMedia` повторяется на файлах:
//! * черновик — скрытый файл `.<имя>.draft` В ТОМ ЖЕ каталоге, где будет итоговый файл (одна
//!   файловая система, значит публикация не копирует байты);
//! * `publish` делает итоговое имя жёсткой ссылкой на черновик и удаляет черновик. Ссылка, в
//!   отличие от `rename`, не перезаписывает существующий файл: чужой снимок не потеряется молча;
//! * `discard` и `Drop` без итога удаляют черновик (контракт: недописанный файл не остаётся);
//! * имя и каталог из запроса проверяются: `..`, абсолютные пути и разделители в имени —
//!   отказ платформы, а не запись за пределами склада.
//!
//! Уборка брошенных черновиков после падения — [`sweep_orphan_drafts`].

use std::fs::File;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use shell_contract::still_media::{
    MediaStoreError, MediaStoreService, PendingMedia, PendingMediaRequest, PublishedMedia,
};

use crate::draft_file::{DRAFT_PREFIX, DRAFT_SUFFIX, DraftError, DraftFile};
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Файловый склад снимков.
pub struct DesktopMediaStore {
    photos_dir: PathBuf,
    journal: RunJournal,
}

impl DesktopMediaStore {
    pub fn new(photos_dir: PathBuf, journal: RunJournal) -> Self {
        Self { photos_dir, journal }
    }
}

impl MediaStoreService for DesktopMediaStore {
    fn create_pending(&self, request: &PendingMediaRequest) -> Result<Box<dyn PendingMedia>, MediaStoreError> {
        let result = self.open_draft(request);
        let detail = format!("{} → {}", request.relative_path, request.display_name);
        match &result {
            Ok(_) => self
                .journal
                .record(StubService::MediaStore, "create_pending", &detail, StubOutcome::Done),
            Err(error) => {
                let detail = format!("{detail}: {error}");
                self.journal
                    .record(StubService::MediaStore, "create_pending", &detail, StubOutcome::Failed);
            }
        }
        result
    }
}

impl DesktopMediaStore {
    fn open_draft(&self, request: &PendingMediaRequest) -> Result<Box<dyn PendingMedia>, MediaStoreError> {
        let (draft, file) =
            DraftFile::create(&self.photos_dir, &request.relative_path, &request.display_name).map_err(media_error)?;
        Ok(Box::new(PendingFile {
            file,
            draft_uri: file_uri(draft.draft_path()),
            draft: Some(draft),
            journal: self.journal.clone(),
        }))
    }
}

/// Открытый черновик снимка. Либо публикуется, либо удаляется; `Drop` без итога удаляет.
struct PendingFile {
    file: File,
    /// `None` — итог уже принят (опубликован или удалён).
    draft: Option<DraftFile>,
    /// Адрес черновика (`file://…`) для `uri()`: кодер открывает файл по нему.
    draft_uri: String,
    journal: RunJournal,
}

impl PendingMedia for PendingFile {
    fn uri(&self) -> &str {
        &self.draft_uri
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), MediaStoreError> {
        let path = self.draft.as_ref().map(DraftFile::draft_path).unwrap_or(Path::new(""));
        self.file.write_all(bytes).map_err(|error| io_error(path, &error))
    }

    fn publish(mut self: Box<Self>) -> Result<PublishedMedia, MediaStoreError> {
        let Some(draft) = self.draft.take() else {
            return Err(MediaStoreError::Platform("черновик уже закрыт".to_owned()));
        };
        let detail = draft.final_path().display().to_string();
        let outcome = draft
            .publish()
            .map(|path| PublishedMedia { uri: file_uri(&path) })
            .map_err(media_error);
        match &outcome {
            Ok(_) => self
                .journal
                .record(StubService::MediaStore, "publish", &detail, StubOutcome::Done),
            Err(error) => {
                let detail = format!("{detail}: {error}");
                self.journal
                    .record(StubService::MediaStore, "publish", &detail, StubOutcome::Failed);
            }
        }
        outcome
    }

    fn discard(mut self: Box<Self>) {
        let Some(draft) = self.draft.take() else {
            return;
        };
        let detail = draft.draft_path().display().to_string();
        draft.discard();
        self.journal
            .record(StubService::MediaStore, "discard", &detail, StubOutcome::Done);
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if let Some(draft) = self.draft.take() {
            // Выброшен без итога (снимок сорвался, паника): недописанный файл не должен остаться.
            let detail = draft.draft_path().display().to_string();
            draft.discard();
            self.journal.record(
                StubService::MediaStore,
                "drop_without_result",
                &detail,
                StubOutcome::Done,
            );
        }
    }
}

fn media_error(error: DraftError) -> MediaStoreError {
    match error {
        DraftError::Refused(reason) => MediaStoreError::Platform(reason),
        DraftError::Io { path, source } => io_error(&path, &source),
    }
}

fn io_error(path: &Path, error: &std::io::Error) -> MediaStoreError {
    MediaStoreError::Io(format!("{}: {error}", path.display()))
}

/// `file://`-адрес пути: байты вне безопасного набора кодируются как `%XX`.
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        let is_safe = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~');
        if is_safe {
            uri.push(char::from(*byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Не удалось убрать брошенные черновики.
#[derive(Debug, thiserror::Error)]
pub enum DraftSweepError {
    #[error("не удалось прочитать каталог {path}: {source}")]
    ReadDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("не удалось удалить черновик {path}: {source}")]
    Remove {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Удаляет оставшиеся черновики файлового склада (после падения процесса посреди снимка).
///
/// Трогает только обычные файлы вида `.<имя>.draft` во всех подкаталогах; ссылки не
/// разыменовываются, опубликованные и чужие файлы не затрагиваются. Нет каталога — нечего
/// убирать: `Ok(0)`. Возвращает число удалённых черновиков.
pub fn sweep_orphan_drafts(photos_dir: &Path) -> Result<usize, DraftSweepError> {
    let entries = match std::fs::read_dir(photos_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(DraftSweepError::ReadDir {
                path: photos_dir.to_owned(),
                source,
            });
        }
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry.map_err(|source| DraftSweepError::ReadDir {
            path: photos_dir.to_owned(),
            source,
        })?;
        let path = entry.path();
        // file_type() у записи каталога не следует за символьными ссылками.
        let kind = entry.file_type().map_err(|source| DraftSweepError::ReadDir {
            path: path.clone(),
            source,
        })?;
        if kind.is_dir() {
            removed += sweep_orphan_drafts(&path)?;
        } else if kind.is_file() && is_draft_name(&entry.file_name().to_string_lossy()) {
            std::fs::remove_file(&path).map_err(|source| DraftSweepError::Remove { path, source })?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// То же, что [`sweep_orphan_drafts`], плюс запись итога в журнал прогона.
pub fn sweep_orphan_drafts_recorded(photos_dir: &Path, journal: &RunJournal) -> Result<usize, DraftSweepError> {
    let result = sweep_orphan_drafts(photos_dir);
    match &result {
        Ok(count) => journal.record(
            StubService::DraftSweep,
            "sweep_orphan_drafts",
            &format!("удалено {count}"),
            StubOutcome::Done,
        ),
        Err(error) => journal.record(
            StubService::DraftSweep,
            "sweep_orphan_drafts",
            &error.to_string(),
            StubOutcome::Failed,
        ),
    }
    result
}

fn is_draft_name(file_name: &str) -> bool {
    file_name.len() > DRAFT_PREFIX.len() + DRAFT_SUFFIX.len()
        && file_name.starts_with(DRAFT_PREFIX)
        && file_name.ends_with(DRAFT_SUFFIX)
}

#[cfg(test)]
#[path = "media_store_tests.rs"]
mod tests;
