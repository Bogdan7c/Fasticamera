//! Версия схемы файла и цепочка миграций `JSON → JSON`.
//!
//! История схемы:
//! - **v1** (сессия 16) — первая версия: `settings`, `shooting`, `imported`.
//!
//! Файл старше текущей версии без шага в таблице считается непереносимым и уходит в карантин;
//! перед первой записью после миграции делается копия старого файла `.pre-v<N>`.

use serde_json::Value;

/// Текущая версия схемы `settings.json`.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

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

/// Продуктовая таблица: на схеме 1 пуста (шаги появятся вместе с v2).
pub const PRODUCT_MIGRATIONS: &[Migration] = &[];

/// Какую схему считать текущей и чем мигрировать. В продукте — [`SchemaPlan::PRODUCT`];
/// тесты подставляют «будущую» схему, чтобы проверить цепочку до появления настоящей v2.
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
