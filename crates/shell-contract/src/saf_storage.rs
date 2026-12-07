//! Контракт выбора и проверки SAF-папок и внешнего USB OTG накопителя на шве Android ↔ Rust (`VD15`).

use serde::Serialize;

use crate::commands::CommandOutcome;

/// Идентификатор асинхронного запроса системного пикера SAF (`ACTION_OPEN_DOCUMENT_TREE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct SafPickRequestId(pub u64);

/// Запрос на выбор произвольной папки или USB OTG через системный SAF-пикер.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SafPickRequest {
    pub id: SafPickRequestId,
    /// Начальный каталог, если нужно открыть пикер рядом с уже выбранным.
    pub initial_tree_uri: Option<String>,
}

/// Итог выбора папки в SAF-пикере.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SafPickOutcome {
    /// Пользователь выбрал папку и приложение получило `persistableUriPermission`.
    Selected {
        tree_uri: String,
        label: String,
        is_removable_usb: bool,
    },
    /// Пользователь закрыл пикер без выбора.
    Cancelled,
    /// Не удалось открыть пикер или сохранить права доступа.
    Unavailable { reason: String },
}

/// Событие-ответ от платформы на [`SafPickRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SafPickResult {
    pub id: SafPickRequestId,
    pub outcome: SafPickOutcome,
}

/// Ожидает ли проверка съёмного USB-накопителя или допускает любую SAF-папку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SafVolumeExpectation {
    /// Обычная SAF-папка (внутренняя память, SD-карта или внешний том).
    AnyDirectory,
    /// Строго внешний съёмный том USB OTG.
    RemovableUsb,
}

/// Результат проверки доступности и остатка свободного места выбранной SAF-папки / USB OTG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SafDirectoryProbe {
    /// Том смонтирован, права на запись есть, место определено.
    Ready {
        label: String,
        is_removable_usb: bool,
        free_bytes: u64,
        total_bytes: u64,
    },
    /// Съёмный USB-том отключён или вставлен другой носитель с иным UUID.
    VolumeDisconnected { reason: String },
    /// Потеряно постоянное разрешение SAF (`persistableUriPermission`).
    PermissionMissing,
    /// Выбранный URI больше не является каталогом или не поддерживает создание файлов.
    NotDirectory { reason: String },
    /// Иная ошибка проверки хранилища.
    Unavailable { reason: String },
}

/// Запись о сохранённом Android `persistableUriPermission` для автоподхвата флешки (`A2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersistedSafTree {
    pub tree_uri: String,
    pub can_read: bool,
    pub can_write: bool,
}

/// Сервис SAF-хранилища и USB OTG на шве Android ↔ Rust.
pub trait SafStorageService: Send + Sync {
    /// Открывает системный пикер `ACTION_OPEN_DOCUMENT_TREE`; ответ приходит событием [`ShellEvent::SafDirectoryPicked`].
    fn request_directory_tree(&self, request: &SafPickRequest) -> CommandOutcome;

    /// Синхронная проверка доступности сохранённого `tree_uri` и свободного места (без создания временных файлов).
    fn inspect_directory_tree(&self, tree_uri: &str, expectation: SafVolumeExpectation) -> SafDirectoryProbe;

    /// Список постоянных SAF-доступов, выданных пользователем ранее.
    fn list_persisted_trees(&self) -> Vec<PersistedSafTree>;
}
