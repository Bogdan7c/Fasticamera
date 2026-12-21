//! Настройки в RAW-сцене: снимок, терпимое развёртывание и разница (сессия sim-05, решения E137, E142).
//!
//! Зачем: порт камеры на ПК играет сцену, снятую на телефоне, и обязан уметь прочитать настройки, записанные
//! СТАРОЙ или НОВОЙ сборкой, чем нынешний набор настроек (E89). Строгое чтение `settings.json` на телефоне
//! остаётся строгим — здесь только отдельный терпимый путь для сцен.
//!
//! Части:
//! - [`snapshot_format`]: конверт снимка и его запись ([`settings_snapshot_text`]);
//! - [`unfolding`]: чтение снимка ([`unfold_settings_snapshot`]) со списком расхождений ([`SettingsDrift`]);
//! - [`changes`]: разница двух наборов настроек и её применение (запись-вход `settings_change`);
//! - `tolerant_tree`: общая механика «принять кусок, только если всё дерево по-прежнему разбирается».

mod changes;
mod drift;
mod snapshot_format;
mod tolerant_tree;
mod unfolding;

#[cfg(test)]
mod tests;

pub use changes::{SettingsApplication, SettingsLeafChange, apply_settings_changes, diff_settings};
pub use drift::{DOCUMENT_PATH_PREFIX, SettingsDrift};
pub use snapshot_format::{EnvelopeError, SETTINGS_SNAPSHOT_FORMAT, settings_snapshot_text};
pub use tolerant_tree::SettingsJsonError;
pub use unfolding::{SettingsUnfoldError, SettingsUnfolding, SnapshotOrigin, unfold_settings_snapshot};
