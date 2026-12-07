//! Форма файла на диске и то, что передаётся потоку записи.

use serde::{Deserialize, Serialize};
use settings_contract::{AppSettings, RestoredShooting, RestoredVideoShooting};

/// Отметки «что уже сделано один раз».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct ImportMarkers {
    /// Выбор белого из `white.json` уже перенесён: повторно не переносим.
    pub legacy_white: bool,
}

/// Всё, что хранится в файле, кроме номера схемы. Это же — «письмо» для потока записи.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct SettingsContent {
    pub settings: AppSettings,
    pub shooting: RestoredShooting,
    pub video_shooting: RestoredVideoShooting,
    pub imported: ImportMarkers,
}

/// Файл на диске (текущая схема). Неизвестное поле или значение вне допустимого — порча файла.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub settings: AppSettings,
    #[serde(default)]
    pub shooting: RestoredShooting,
    #[serde(default)]
    pub video_shooting: RestoredVideoShooting,
    #[serde(default)]
    pub imported: ImportMarkers,
}

impl SettingsDocument {
    pub(crate) fn from_content(content: &SettingsContent, schema_version: u32) -> Self {
        Self {
            schema_version,
            settings: content.settings.clone(),
            shooting: content.shooting,
            video_shooting: content.video_shooting,
            imported: content.imported,
        }
    }

    pub(crate) fn into_content(self) -> SettingsContent {
        SettingsContent {
            settings: self.settings,
            shooting: self.shooting,
            video_shooting: self.video_shooting,
            imported: self.imported,
        }
    }
}
