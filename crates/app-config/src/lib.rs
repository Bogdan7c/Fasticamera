//! Единственный владелец `settings.json` Fasticamera (решения 346–353).
//!
//! Что делает crate:
//! - [`SettingsStore`] держит настройки в памяти и отдаёт дешёвый неизменяемый снимок
//!   (`Arc<SettingsSnapshot>`); поток рендера зовёт только `snapshot`/`apply`/`remember_shooting`
//!   и никогда не ждёт диск;
//! - отдельный поток `fasticamera-settings` пишет файл атомарно («последний побеждает»);
//! - файл версионируется и мигрирует цепочкой шагов; испорченный файл уходит в карантин
//!   `<имя>.corrupt-<unix-мс>`, а файл НОВЕЕ нашей версии не трогается вообще;
//! - память съёмки (aspect, RAW, EV по тумблерам «Сохранять …») лежит в том же файле;
//! - выбор белого из прежнего `white.json` переносится один раз ([`LegacyWhiteSource`]);
//! - значения, закреплённые параметрами запуска поверх настроек ([`LaunchPins`]: частота замера автоматики и
//!   тумблер «RAW Scene»), живут только в процессе: в снимок и в `settings.json` не попадают.
//!
//! - снимок настроек для RAW-сцены, его терпимое развёртывание и разница настроек — модуль `scene_settings`
//!   (сессия sim-05, E137/E142); строгое чтение `settings.json` он не меняет.
//!
//! Словарь значений — в `settings-contract`; crate видит только его.

mod apply;
mod config;
mod document;
mod file;
mod legacy;
mod removed_settings;
mod scene_settings;
mod schema;
mod shooting;
mod store;
mod writer;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

pub use config::{ConfigError, LaunchPins, StoreConfig, StoreMode};
pub use file::{PRE_MIGRATION_BACKUP_MARKER, QUARANTINE_FILE_MARKER, SaveFailure};
pub use legacy::{LegacyWhiteChoices, LegacyWhiteSource};
pub use scene_settings::{
    DOCUMENT_PATH_PREFIX, EnvelopeError, SETTINGS_SNAPSHOT_FORMAT, SettingsApplication, SettingsDrift,
    SettingsJsonError, SettingsLeafChange, SettingsUnfoldError, SettingsUnfolding, SnapshotOrigin,
    apply_settings_changes, diff_settings, settings_snapshot_text, unfold_settings_snapshot,
};
pub use schema::{CURRENT_SCHEMA_VERSION, Migration, MigrationError, PRODUCT_MIGRATIONS};
pub use shooting::RememberOutcome;
pub use store::{ChangeOutcome, FlushOutcome, LeafChangeOutcome, LoadOutcome, OpenedSettings, SettingsStore};
pub use writer::PersistenceOutcome;
