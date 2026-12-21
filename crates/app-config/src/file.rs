//! Файл `settings.json`: чтение с миграцией, карантин, атомарная запись.
//!
//! Гарантии записи: «временный файл рядом → `write_all` → `sync_all` → `rename` поверх → sync
//! каталога». Прерванная запись оставляет прежний файл целым; забытый `.tmp` при следующей
//! записи просто перезаписывается и читателем не используется.
//!
//! Отличие от `look-presets`: файл НОВЕЕ нашей версии здесь НЕ уходит в карантин. Владелец мог
//! поставить более новую сборку и откатиться на старую; старая не имеет права переименовать
//! или затереть его файл, иначе новая сборка потеряет настройки. Поэтому такой файл остаётся на
//! месте, а запись запрещается ([`ReadResult::Newer`]).

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::config::StoreConfig;
use crate::document::{SettingsContent, SettingsDocument};
use crate::removed_settings::strip_removed_settings_groups;
use crate::schema::{MigrationError, SCHEMA_VERSION_FIELD, SchemaPlan};

/// Метка карантинного файла: `<имя>.corrupt-<unix-мс>` (формат — контракт диагностики).
pub const QUARANTINE_FILE_MARKER: &str = ".corrupt-";
/// Метка копии файла старой схемы: `<имя>.pre-v<версия>`.
pub const PRE_MIGRATION_BACKUP_MARKER: &str = ".pre-v";

/// Цель для `tracing`.
pub(crate) const LOG_TARGET: &str = "fasticamera::app_config";

/// Почему запись не удалась (прежний файл при этом цел).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaveFailure {
    /// Не удалось превратить настройки в JSON.
    #[error("сериализация: {0}")]
    Serialize(String),
    /// Не удалось сохранить копию файла старой схемы.
    #[error("копия перед миграцией: {0}")]
    Backup(String),
    /// Не удалось создать временный файл.
    #[error("создание временного файла: {0}")]
    CreateTemp(String),
    /// Не удалось записать временный файл.
    #[error("запись временного файла: {0}")]
    Write(String),
    /// Не удалось сбросить временный файл на диск.
    #[error("сброс временного файла на диск: {0}")]
    Sync(String),
    /// Не удалось заменить основной файл.
    #[error("замена основного файла: {0}")]
    Replace(String),
}

/// Чем закончилась успешная запись.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveCommit {
    /// Файл заменён и каталог сброшен на диск.
    Durable,
    /// Файл заменён, но каталог на диск не подтверждён (не потеря данных).
    DirectoryUnconfirmed(String),
}

/// Почему файл признан испорченным.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CorruptionReason {
    #[error("файл не JSON: {0}")]
    NotJson(String),
    #[error("нет числового поля schema_version не меньше 1")]
    MissingSchemaVersion,
    #[error("миграция схемы не удалась: {0}")]
    MigrationFailed(MigrationError),
    #[error("форма файла не совпала со схемой: {0}")]
    InvalidShape(String),
}

/// Результат чтения файла.
pub(crate) enum ReadResult {
    /// Файла нет.
    Missing,
    /// Файл прочитан (`migrated_from` — исходная версия, если мигрировали).
    Loaded {
        content: SettingsContent,
        migrated_from: Option<u32>,
    },
    /// Файл испорчен.
    Corrupt(CorruptionReason),
    /// Файл записан более новой версией.
    Newer { found: u32 },
    /// Файл есть, но не читается.
    Unreadable(String),
}

/// Файл настроек: пути и разовая копия после миграции.
#[derive(Debug)]
pub(crate) struct SettingsFile {
    path: PathBuf,
    temp_path: PathBuf,
    schema: SchemaPlan,
    /// `Some(версия)` — первая запись обязана сначала скопировать исходный файл этой версии.
    pending_backup_of_version: Option<u32>,
}

impl SettingsFile {
    pub(crate) fn new(directory: &Path, config: &StoreConfig, schema: SchemaPlan) -> Self {
        Self {
            path: directory.join(&config.file_name),
            temp_path: directory.join(format!("{}{}", config.file_name, config.temp_file_suffix)),
            schema,
            pending_backup_of_version: None,
        }
    }

    /// Просит сделать копию файла старой схемы перед первой записью.
    pub(crate) fn expect_backup_before_first_save(&mut self, version: u32) {
        self.pending_backup_of_version = Some(version);
    }

    /// Читает файл и приводит к текущей схеме. Файл не меняет.
    pub(crate) fn read(&self) -> ReadResult {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return ReadResult::Missing,
            Err(error) => return ReadResult::Unreadable(error.to_string()),
        };
        let document: Value = match serde_json::from_slice(&bytes) {
            Ok(document) => document,
            Err(error) => return ReadResult::Corrupt(CorruptionReason::NotJson(error.to_string())),
        };
        let found = document
            .get(SCHEMA_VERSION_FIELD)
            .and_then(Value::as_u64)
            .and_then(|version| u32::try_from(version).ok())
            .filter(|version| *version >= 1);
        let Some(found) = found else {
            return ReadResult::Corrupt(CorruptionReason::MissingSchemaVersion);
        };
        if found > self.schema.current_version {
            return ReadResult::Newer { found };
        }
        let migrated_from = (found < self.schema.current_version).then_some(found);
        let mut document = match self.schema.migrate(document, found) {
            Ok(document) => document,
            Err(error) => return ReadResult::Corrupt(CorruptionReason::MigrationFailed(error)),
        };
        // Убираем устаревшее поле `settings.video.dual_cam.layout` из ранней v2-схемы (отменено в сессии video 09).
        strip_legacy_dual_cam_layout(&mut document);
        // Группы, удалённые из словаря, но лежащие в ранее записанных файлах (иначе строгий разбор отвергнет файл).
        strip_removed_settings_groups(&mut document);
        match serde_json::from_value::<SettingsDocument>(document) {
            Ok(parsed) => ReadResult::Loaded {
                content: parsed.into_content(),
                migrated_from,
            },
            Err(error) => ReadResult::Corrupt(CorruptionReason::InvalidShape(error.to_string())),
        }
    }

    /// Убирает испорченный файл в `<имя>.corrupt-<unix-мс>`. Возвращает имя карантинного файла.
    pub(crate) fn quarantine(&self) -> Result<String, String> {
        let target = self.free_quarantine_path();
        fs::rename(&self.path, &target).map_err(|error| error.to_string())?;
        Ok(target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default())
    }

    /// Свободное имя карантина: время в мс, при совпадении — числовой хвост.
    fn free_quarantine_path(&self) -> PathBuf {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            // Часы до 1970 года: берём 0, имя всё равно уникализируется хвостом.
            .unwrap_or(0);
        let base = format!("{}{QUARANTINE_FILE_MARKER}{now_ms}", self.file_name_lossy());
        let mut candidate = self.path.with_file_name(&base);
        let mut attempt = 1_u32;
        while candidate.exists() {
            candidate = self.path.with_file_name(format!("{base}-{attempt}"));
            attempt += 1;
        }
        candidate
    }

    /// Атомарно записывает содержимое.
    pub(crate) fn save(&mut self, content: &SettingsContent) -> Result<SaveCommit, SaveFailure> {
        let document = SettingsDocument::from_content(content, self.schema.current_version);
        let bytes = serde_json::to_vec_pretty(&document).map_err(|error| SaveFailure::Serialize(error.to_string()))?;
        self.back_up_pre_migration_file()?;
        self.write_temp_file(&bytes)?;
        if let Err(error) = fs::rename(&self.temp_path, &self.path) {
            self.discard_temp_file();
            return Err(SaveFailure::Replace(error.to_string()));
        }
        Ok(match self.sync_directory() {
            Ok(()) => SaveCommit::Durable,
            Err(reason) => SaveCommit::DirectoryUnconfirmed(reason),
        })
    }

    /// Копирует файл старой схемы рядом ровно один раз (`create_new`: существующую копию не затираем).
    fn back_up_pre_migration_file(&mut self) -> Result<(), SaveFailure> {
        let Some(version) = self.pending_backup_of_version else {
            return Ok(());
        };
        let source = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            // Файл исчез: копировать нечего, терять тоже нечего.
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.pending_backup_of_version = None;
                return Ok(());
            }
            Err(error) => return Err(SaveFailure::Backup(error.to_string())),
        };
        let base = format!("{}{PRE_MIGRATION_BACKUP_MARKER}{version}", self.file_name_lossy());
        let mut attempt = 0_u32;
        loop {
            let name = if attempt == 0 {
                base.clone()
            } else {
                format!("{base}-{attempt}")
            };
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.path.with_file_name(&name))
            {
                Ok(mut copy) => {
                    copy.write_all(&source)
                        .and_then(|()| copy.sync_all())
                        .map_err(|error| SaveFailure::Backup(error.to_string()))?;
                    tracing::info!(target: LOG_TARGET, backup = %name, "файл настроек старой схемы сохранён перед миграцией");
                    self.pending_backup_of_version = None;
                    return Ok(());
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => attempt += 1,
                Err(error) => return Err(SaveFailure::Backup(error.to_string())),
            }
        }
    }

    /// Пишет и сбрасывает на диск временный файл (забытый от прошлой записи перезаписывается).
    fn write_temp_file(&self, bytes: &[u8]) -> Result<(), SaveFailure> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&self.temp_path)
            .map_err(|error| SaveFailure::CreateTemp(error.to_string()))?;
        let written = file
            .write_all(bytes)
            .map_err(|error| SaveFailure::Write(error.to_string()))
            .and_then(|()| file.sync_all().map_err(|error| SaveFailure::Sync(error.to_string())));
        if written.is_err() {
            self.discard_temp_file();
        }
        written
    }

    /// Убирает временный файл после сбоя; неудача уборки не критична, но не молчит.
    fn discard_temp_file(&self) {
        if let Err(error) = fs::remove_file(&self.temp_path)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(target: LOG_TARGET, %error, "не удалось убрать временный файл настроек");
        }
    }

    /// Сбрасывает каталог на диск, чтобы переименование пережило отключение питания.
    #[cfg(unix)]
    fn sync_directory(&self) -> Result<(), String> {
        let directory = self.path.parent().unwrap_or_else(|| Path::new("."));
        File::open(directory)
            .and_then(|handle| handle.sync_all())
            .map_err(|error| error.to_string())
    }

    #[cfg(not(unix))]
    fn sync_directory(&self) -> Result<(), String> {
        Ok(())
    }

    fn file_name_lossy(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Убирает отменённое поле `settings.video.dual_cam.layout` из старых файлов схемы v2,
/// чтобы сохранённый ранее `settings.json` продолжал читаться без карантина.
pub(crate) fn strip_legacy_dual_cam_layout(document: &mut Value) {
    if let Some(dual_cam) = document
        .get_mut("settings")
        .and_then(Value::as_object_mut)
        .and_then(|s| s.get_mut("video"))
        .and_then(Value::as_object_mut)
        .and_then(|v| v.get_mut("dual_cam"))
        .and_then(Value::as_object_mut)
    {
        dual_cam.remove("layout");
    }
}
