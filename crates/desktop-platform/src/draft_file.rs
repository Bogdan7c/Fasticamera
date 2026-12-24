//! Черновик выходного файла настольной сборки: общий для снимков (`stubs::media_store`) и записи видео
//! (`recorder`). Повторяет модель `PendingMedia` телефона на файлах.
//!
//! * черновик — скрытый файл `.<имя>.draft` В ТОМ ЖЕ каталоге, где будет итоговый файл (одна файловая система,
//!   значит публикация не копирует байты);
//! * [`DraftFile::publish`] в складе снимков и роликов делает итоговое имя жёсткой ссылкой на черновик и удаляет
//!   черновик. Ссылка, в отличие от `rename`, не перезаписывает существующий файл: чужой снимок не потеряется молча;
//! * файл по прямому пути ([`DraftFile::create_at`]) — рабочий файл самого приложения с постоянным именем (сценарии
//!   пишут так каждый прогон), поэтому новый заменяет старый, как на телефоне;
//! * брошенный без публикации черновик удаляется при `Drop`, недописанный файл не остаётся;
//! * имя и каталог из запроса проверяются: `..`, абсолютные пути и разделители в имени — отказ, а не запись за
//!   пределами склада.

use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};

/// Префикс имени черновика.
pub(crate) const DRAFT_PREFIX: &str = ".";
/// Суффикс имени черновика.
pub(crate) const DRAFT_SUFFIX: &str = ".draft";
/// Предел длины имени файла в Linux (байт) за вычетом префикса и суффикса черновика.
const MAX_DISPLAY_NAME_BYTES: usize = 255 - DRAFT_PREFIX.len() - DRAFT_SUFFIX.len();

/// Почему черновик не создан или не опубликован.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DraftError {
    /// Имя или каталог из запроса недопустимы.
    #[error("{0}")]
    Refused(String),
    /// Ошибка файловой системы с путём, на котором она случилась.
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Что делать при публикации, если файл с таким именем уже есть.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExistingFile {
    /// Оставить его и отказать в публикации.
    Keep,
    /// Заменить новым.
    Replace,
}

/// Открытый черновик. Пока он не опубликован и не отброшен, `Drop` удаляет файл.
#[derive(Debug)]
pub(crate) struct DraftFile {
    draft_path: PathBuf,
    final_path: PathBuf,
    existing: ExistingFile,
    /// Итог уже принят (опубликован или удалён): `Drop` больше ничего не делает.
    settled: bool,
}

impl DraftFile {
    /// Создаёт черновик файла `display_name` в подкаталоге `relative_path` склада `root` и открывает его на чтение и
    /// запись (муксеру нужна перемотка).
    pub(crate) fn create(root: &Path, relative_path: &str, display_name: &str) -> Result<(Self, File), DraftError> {
        validate_display_name(display_name)?;
        let relative = validate_relative_dir(relative_path)?;
        Self::create_in(root.join(relative), display_name, ExistingFile::Keep)
    }

    /// Черновик по полному пути итогового файла (цель «прямой путь»); публикация заменит прежний файл.
    pub(crate) fn create_at(final_path: &Path) -> Result<(Self, File), DraftError> {
        let name = final_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| DraftError::Refused(format!("у пути {final_path:?} нет имени файла")))?;
        validate_display_name(name)?;
        let directory = final_path.parent().filter(|parent| !parent.as_os_str().is_empty());
        Self::create_in(
            directory.unwrap_or(Path::new(".")).to_owned(),
            name,
            ExistingFile::Replace,
        )
    }

    fn create_in(directory: PathBuf, display_name: &str, existing: ExistingFile) -> Result<(Self, File), DraftError> {
        std::fs::create_dir_all(&directory).map_err(|source| io_error(&directory, source))?;
        let final_path = directory.join(display_name);
        let draft_path = directory.join(draft_file_name(display_name));
        // create_new: два файла с одним именем не пишут в один черновик одновременно.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&draft_path)
            .map_err(|source| io_error(&draft_path, source))?;
        Ok((
            Self {
                draft_path,
                final_path,
                existing,
                settled: false,
            },
            file,
        ))
    }

    /// Путь черновика.
    pub(crate) fn draft_path(&self) -> &Path {
        &self.draft_path
    }

    /// Путь, под которым файл появится после публикации.
    pub(crate) fn final_path(&self) -> &Path {
        &self.final_path
    }

    /// Сбрасывает байты на диск и даёт черновику итоговое имя. Что бы ни случилось, черновик после этого удалён.
    pub(crate) fn publish(mut self) -> Result<PathBuf, DraftError> {
        let outcome = self.link_final_name();
        self.settled = true;
        self.remove_draft();
        outcome.map(|()| self.final_path.clone())
    }

    /// Удаляет черновик, итогового файла не будет.
    pub(crate) fn discard(mut self) {
        self.settled = true;
        self.remove_draft();
    }

    fn link_final_name(&self) -> Result<(), DraftError> {
        // Сбрасываем через отдельный дескриптор: `fsync` относится к файлу, а не к тому, кто его писал.
        File::open(&self.draft_path)
            .and_then(|file| file.sync_all())
            .map_err(|source| io_error(&self.draft_path, source))?;
        match self.existing {
            // hard_link не перезаписывает: существующий файл даёт AlreadyExists, а не потерю данных.
            ExistingFile::Keep => std::fs::hard_link(&self.draft_path, &self.final_path),
            ExistingFile::Replace => std::fs::rename(&self.draft_path, &self.final_path),
        }
        .map_err(|source| io_error(&self.final_path, source))
    }

    /// Удаляет файл черновика. Отсутствие файла — не ошибка (уже убран), прочее — в лог.
    fn remove_draft(&self) {
        match std::fs::remove_file(&self.draft_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                target: "desktop_platform::draft_file",
                path = %self.draft_path.display(),
                %error,
                "черновик не удалён"
            ),
        }
    }
}

impl Drop for DraftFile {
    fn drop(&mut self) {
        if !self.settled {
            self.remove_draft();
        }
    }
}

fn io_error(path: &Path, source: std::io::Error) -> DraftError {
    DraftError::Io {
        path: path.to_owned(),
        source,
    }
}

fn draft_file_name(display_name: &str) -> String {
    format!("{DRAFT_PREFIX}{display_name}{DRAFT_SUFFIX}")
}

/// Имя файла — одно звено без разделителей; скрытые имена запрещены, чтобы итоговый файл никогда не совпал с
/// шаблоном черновика и не был «убран» уборкой.
fn validate_display_name(name: &str) -> Result<(), DraftError> {
    let refuse = |why: &str| Err(DraftError::Refused(format!("недопустимое имя файла {name:?}: {why}")));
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
fn validate_relative_dir(relative: &str) -> Result<PathBuf, DraftError> {
    let mut clean = PathBuf::new();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DraftError::Refused(format!(
                    "каталог {relative:?} выходит за пределы склада"
                )));
            }
        }
    }
    Ok(clean)
}
