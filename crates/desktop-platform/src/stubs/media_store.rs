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

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use shell_contract::still_media::{
    MediaStoreError, MediaStoreService, PendingMedia, PendingMediaRequest, PublishedMedia,
};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Префикс имени черновика.
const DRAFT_PREFIX: &str = ".";
/// Суффикс имени черновика.
const DRAFT_SUFFIX: &str = ".draft";
/// Предел длины имени файла в Linux (байт) за вычетом префикса и суффикса черновика.
const MAX_DISPLAY_NAME_BYTES: usize = 255 - DRAFT_PREFIX.len() - DRAFT_SUFFIX.len();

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
        validate_display_name(&request.display_name)?;
        let relative = validate_relative_dir(&request.relative_path)?;
        let target_dir = self.photos_dir.join(relative);
        std::fs::create_dir_all(&target_dir).map_err(|error| io_error(&target_dir, &error))?;
        let final_path = target_dir.join(&request.display_name);
        let draft_path = target_dir.join(draft_file_name(&request.display_name));
        // create_new: два снимка с одним именем не пишут в один черновик одновременно.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&draft_path)
            .map_err(|error| io_error(&draft_path, &error))?;
        Ok(Box::new(PendingFile {
            file,
            draft_uri: file_uri(&draft_path),
            draft_path,
            final_path,
            journal: self.journal.clone(),
            settled: false,
        }))
    }
}

/// Открытый черновик. Либо публикуется, либо удаляется; `Drop` без итога удаляет.
struct PendingFile {
    file: File,
    draft_path: PathBuf,
    /// Адрес черновика (`file://…`) для `uri()`: кодер открывает файл по нему.
    draft_uri: String,
    final_path: PathBuf,
    journal: RunJournal,
    /// Итог уже принят (опубликован или удалён): `Drop` больше ничего не делает.
    settled: bool,
}

impl PendingFile {
    /// Удаляет файл черновика. Отсутствие файла — не ошибка (уже убран), прочее — в лог.
    fn remove_draft(&self) {
        match std::fs::remove_file(&self.draft_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                target: "desktop_platform::media_store",
                path = %self.draft_path.display(),
                %error,
                "черновик снимка не удалён"
            ),
        }
    }
}

impl PendingMedia for PendingFile {
    fn uri(&self) -> &str {
        &self.draft_uri
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), MediaStoreError> {
        self.file
            .write_all(bytes)
            .map_err(|error| io_error(&self.draft_path, &error))
    }

    fn publish(mut self: Box<Self>) -> Result<PublishedMedia, MediaStoreError> {
        let outcome = publish_draft(&self);
        // Что бы ни случилось, итог принят: при ошибке черновик убирается (так требует контракт).
        self.settled = true;
        self.remove_draft();
        let detail = self.final_path.display().to_string();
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
        self.settled = true;
        self.remove_draft();
        let detail = self.draft_path.display().to_string();
        self.journal
            .record(StubService::MediaStore, "discard", &detail, StubOutcome::Done);
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.settled {
            // Выброшен без итога (снимок сорвался, паника): недописанный файл не должен остаться.
            self.remove_draft();
            let detail = self.draft_path.display().to_string();
            self.journal.record(
                StubService::MediaStore,
                "drop_without_result",
                &detail,
                StubOutcome::Done,
            );
        }
    }
}

/// Сбрасывает байты на диск и делает итоговое имя жёсткой ссылкой на черновик.
fn publish_draft(pending: &PendingFile) -> Result<PublishedMedia, MediaStoreError> {
    pending
        .file
        .sync_all()
        .map_err(|error| io_error(&pending.draft_path, &error))?;
    // hard_link не перезаписывает: существующий файл даёт AlreadyExists, а не потерю снимка.
    std::fs::hard_link(&pending.draft_path, &pending.final_path)
        .map_err(|error| io_error(&pending.final_path, &error))?;
    Ok(PublishedMedia {
        uri: file_uri(&pending.final_path),
    })
}

fn draft_file_name(display_name: &str) -> String {
    format!("{DRAFT_PREFIX}{display_name}{DRAFT_SUFFIX}")
}

/// Имя файла — одно звено без разделителей; скрытые имена запрещены, чтобы итоговый файл
/// никогда не совпал с шаблоном черновика и не был «убран» уборкой.
fn validate_display_name(name: &str) -> Result<(), MediaStoreError> {
    let refuse = |why: &str| {
        Err(MediaStoreError::Platform(format!(
            "недопустимое имя файла {name:?}: {why}"
        )))
    };
    if name.is_empty() {
        return refuse("пустое");
    }
    if name.starts_with('.') {
        return refuse("скрытые имена зарезервированы под черновики");
    }
    if name.contains('/') || name.contains('\0') {
        return refuse("разделитель пути или NUL");
    }
    if name.len() > MAX_DISPLAY_NAME_BYTES {
        return refuse("слишком длинное");
    }
    Ok(())
}

/// Каталог внутри склада: только обычные звенья (`DCIM/Camera`); `..`, корень и диск — отказ.
fn validate_relative_dir(relative: &str) -> Result<PathBuf, MediaStoreError> {
    let mut clean = PathBuf::new();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(MediaStoreError::Platform(format!(
                    "каталог {relative:?} выходит за пределы склада снимков"
                )));
            }
        }
    }
    Ok(clean)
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
