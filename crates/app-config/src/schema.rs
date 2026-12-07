//! Версия схемы файла и цепочка миграций `JSON → JSON`.
//!
//! История схемы:
//! - **v1** (сессия 16) — первая версия: `settings`, `shooting`, `imported`.
//! - **v2** (план `video`, сессия 01) — добавлены `settings.video`, видео-тумблеры в
//!   `settings.preserve` (`video_format = keep` по ум.) и `video_shooting`.
//!
//! Файл старше текущей версии без шага в таблице считается непереносимым и уходит в карантин;
//! перед первой записью после миграции делается копия старого файла `.pre-v<N>`.

use serde_json::Value;

/// Текущая версия схемы `settings.json`.
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// Имя поля с версией в корне JSON.
pub(crate) const SCHEMA_VERSION_FIELD: &str = "schema_version";

/// Ошибка миграции.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MigrationError {
    /// В таблице нет шага «из этой версии».
    #[error("нет шага миграции из версии {from_version}")]
    NoStep {
        /// Версия, из которой шага нет.
        from_version: u32,
    },
    /// Шаг сказал, что содержимое не переносится.
    #[error("шаг миграции из версии {from_version} не выполнен: {reason}")]
    StepFailed {
        /// Версия, из которой шли.
        from_version: u32,
        /// Причина от шага.
        reason: String,
    },
    /// Корень документа не объект JSON: версию некуда записать.
    #[error("корень файла настроек не объект JSON")]
    RootNotObject,
}

/// Один шаг «версия N → N+1». Функция чистая: без ввода-вывода. Версию в документе обновляет прогон.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Версия, которую шаг умеет читать.
    pub from_version: u32,
    /// Преобразование документа.
    pub step: fn(Value) -> Result<Value, MigrationError>,
}

/// Шаг v1 → v2: проверяет структуру корня и `settings`, сохраняет все фото-настройки;
/// недостающие секции `settings.video`, `preserve.video_*` и `video_shooting` подставит `serde(default)`.
fn migrate_v1_to_v2(document: Value) -> Result<Value, MigrationError> {
    let root = document.as_object().ok_or(MigrationError::RootNotObject)?;
    if let Some(settings) = root.get("settings")
        && !settings.is_object()
    {
        return Err(MigrationError::StepFailed {
            from_version: 1,
            reason: "поле settings должно быть объектом JSON".to_owned(),
        });
    }
    Ok(document)
}

/// Продуктовая таблица миграций `settings.json`.
pub const PRODUCT_MIGRATIONS: &[Migration] = &[Migration {
    from_version: 1,
    step: migrate_v1_to_v2,
}];

/// Какую схему считать текущей и чем мигрировать. В продукте — [`SchemaPlan::PRODUCT`];
/// тесты подставляют «будущую» схему, чтобы проверить цепочку до появления следующей версии.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SchemaPlan {
    /// Версия, в которой мы пишем и которую понимаем.
    pub current_version: u32,
    /// Шаги миграции.
    pub migrations: &'static [Migration],
}

impl SchemaPlan {
    /// Продуктовая схема.
    pub(crate) const PRODUCT: Self = Self {
        current_version: CURRENT_SCHEMA_VERSION,
        migrations: PRODUCT_MIGRATIONS,
    };

    /// Прогоняет шаги от `from_version` до текущей версии.
    pub(crate) fn migrate(&self, mut document: Value, from_version: u32) -> Result<Value, MigrationError> {
        let mut version = from_version;
        while version < self.current_version {
            let migration = self
                .migrations
                .iter()
                .find(|migration| migration.from_version == version)
                .ok_or(MigrationError::NoStep { from_version: version })?;
            document = (migration.step)(document)?;
            version += 1;
            let object = document.as_object_mut().ok_or(MigrationError::RootNotObject)?;
            object.insert(SCHEMA_VERSION_FIELD.to_owned(), Value::from(version));
        }
        Ok(document)
    }
}
