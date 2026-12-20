//! Конфиг хранилища настроек: имя файла, режим, частота записи.

use serde::{Deserialize, Serialize};
use settings_contract::{DebugSettings, MeteringPeriod, PausePreviewSwitch, RawSceneSwitch};

/// Самый длинный допустимый интервал между записями: больше — правка успеет потеряться при закрытии.
const MAX_WRITE_INTERVAL_MS: u64 = 10_000;
/// Самое длинное ожидание `flush` и закрытия.
const MAX_FLUSH_TIMEOUT_MS: u64 = 30_000;

/// Где живут настройки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreMode {
    /// Файл в папке приложения — рабочий режим.
    #[default]
    File,
    /// Только память, файлов не создаём (тесты экрана, режимы без диска).
    InMemory,
}

/// Ошибка проверки конфига; в тексте всегда есть имя поля.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Имя файла пусто или с разделителем пути.
    #[error("file_name: недопустимое имя файла {value:?} (нужно простое имя без каталогов)")]
    InvalidFileName {
        /// Что пришло.
        value: String,
    },
    /// Суффикс временного файла пуст: временный файл совпал бы с основным.
    #[error("temp_file_suffix: суффикс временного файла не должен быть пустым")]
    EmptyTempSuffix,
    /// Интервал записи слишком велик.
    #[error("min_write_interval_ms: {value} мс больше допустимых {MAX_WRITE_INTERVAL_MS} мс")]
    WriteIntervalTooLong {
        /// Что пришло.
        value: u64,
    },
    /// Ожидание сброса нулевое или слишком длинное.
    #[error("flush_timeout_ms: {value} мс вне допустимого (от 1 до {MAX_FLUSH_TIMEOUT_MS} мс)")]
    FlushTimeoutOutOfRange {
        /// Что пришло.
        value: u64,
    },
}

/// Значения пунктов настроек, закреплённые параметрами запуска (приёмка и замеры на телефоне).
///
/// Закреплённое значение сильнее того, что лежит в настройках, но в `settings.json` НЕ попадает и снимка не меняет:
/// после запуска без закрепления действует выбор человека, как раньше. Получатели значения (старт приложения и
/// исполнитель настроек экрана) спрашивают итог у хранилища ([`crate::SettingsStore::launch_pins`]), а не сравнивают
/// сами. Закрепляются: частота замера автоматики (FR39), тумблер «RAW Scene» (sim-04) и тумблер «Pause Preview»
/// (FR106): сценарий на телефоне задаёт их флагами, а режим `settings_memory none` иначе молча затёр бы флаг
/// умолчанием настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LaunchPins {
    /// Частота замера автоматики на этот запуск; `None` — решает настройка.
    pub metering_period: Option<MeteringPeriod>,
    /// Тумблер записи RAW-сцены на этот запуск; `None` — решает настройка. Закреп `Off` тоже закреп: он прячет
    /// включённый человеком тумблер (замер без сцены), а не «ничего не задано».
    #[serde(deserialize_with = "raw_scene_pin_from_launch_config")]
    pub raw_scene: Option<RawSceneSwitch>,
    /// Тумблер «Pause Preview» на этот запуск (FR106); `None` — решает настройка. Закреп `Off` тоже закреп: приёмка
    /// на телефоне может раздавать сцены при живой камере, даже если человек оставил паузу включённой.
    #[serde(deserialize_with = "pause_preview_pin_from_launch_config")]
    pub pause_preview: Option<PausePreviewSwitch>,
}

/// Разбор закрепа `raw_scene` из конфига запуска: serde-ошибка варианта не называет поля, а запуск обязан
/// отвергаться с ИМЕНЕМ поля (как остальные ошибки конфига), поэтому имя добавляется здесь.
fn raw_scene_pin_from_launch_config<'de, D>(deserializer: D) -> Result<Option<RawSceneSwitch>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<RawSceneSwitch>::deserialize(deserializer)
        .map_err(|error| serde::de::Error::custom(format!("launch_pins.raw_scene: {error}")))
}

/// Разбор закрепа `pause_preview` из конфига запуска: имя поля в ошибке — по той же причине, что у `raw_scene`.
fn pause_preview_pin_from_launch_config<'de, D>(deserializer: D) -> Result<Option<PausePreviewSwitch>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<PausePreviewSwitch>::deserialize(deserializer)
        .map_err(|error| serde::de::Error::custom(format!("launch_pins.pause_preview: {error}")))
}

impl LaunchPins {
    /// Частота замера, которая действует на самом деле: закреплённая запуском, иначе выбранная человеком.
    pub fn metering_period_over(&self, chosen: MeteringPeriod) -> MeteringPeriod {
        self.metering_period.unwrap_or(chosen)
    }

    /// Тумблер записи сцены, который действует на самом деле: закреплённый запуском, иначе выбранный человеком.
    pub fn raw_scene_over(&self, chosen: RawSceneSwitch) -> RawSceneSwitch {
        self.raw_scene.unwrap_or(chosen)
    }

    /// Тумблер паузы камеры, который действует на самом деле: закреплённый запуском, иначе выбранный человеком.
    pub fn pause_preview_over(&self, chosen: PausePreviewSwitch) -> PausePreviewSwitch {
        self.pause_preview.unwrap_or(chosen)
    }

    /// Группа «Debug» с действующими тумблерами сцены и паузы камеры: закреп запуска подменяет только `raw_scene` и
    /// `pause_preview`, остальные поля (журнал, слои, сетки) остаются выбором человека. Именно эту группу получают
    /// потребители, которым нужен итог (журнал «чёрного ящика», экран, исполнитель настроек), а не снимок с диска.
    pub fn debug_over(&self, chosen: DebugSettings) -> DebugSettings {
        DebugSettings {
            raw_scene: self.raw_scene_over(chosen.raw_scene),
            pause_preview: self.pause_preview_over(chosen.pause_preview),
            ..chosen
        }
    }
}

/// Настройки самого хранилища (не пользовательские настройки).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StoreConfig {
    /// Имя файла в папке приложения.
    pub file_name: String,
    /// Суффикс временного файла записи (`settings.json.tmp`).
    pub temp_file_suffix: String,
    /// Режим хранения.
    pub mode: StoreMode,
    /// Не чаще одной записи на диск за столько мс (серия правок склеивается). Как `white.json`: 250.
    pub min_write_interval_ms: u64,
    /// Сколько ждать дописывания при `flush` и закрытии, мс. `[estimate]` 2 с с запасом на медленный флеш.
    pub flush_timeout_ms: u64,
    /// Значения, закреплённые параметрами запуска поверх настроек (в файл не пишутся).
    pub launch_pins: LaunchPins,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            file_name: "settings.json".to_owned(),
            temp_file_suffix: ".tmp".to_owned(),
            mode: StoreMode::File,
            min_write_interval_ms: 250,
            flush_timeout_ms: 2_000,
            launch_pins: LaunchPins::default(),
        }
    }
}

impl StoreConfig {
    /// Проверяет конфиг; первая найденная ошибка называет поле.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let name = self.file_name.as_str();
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err(ConfigError::InvalidFileName {
                value: self.file_name.clone(),
            });
        }
        if self.temp_file_suffix.is_empty() {
            return Err(ConfigError::EmptyTempSuffix);
        }
        if self.min_write_interval_ms > MAX_WRITE_INTERVAL_MS {
            return Err(ConfigError::WriteIntervalTooLong {
                value: self.min_write_interval_ms,
            });
        }
        if self.flush_timeout_ms == 0 || self.flush_timeout_ms > MAX_FLUSH_TIMEOUT_MS {
            return Err(ConfigError::FlushTimeoutOutOfRange {
                value: self.flush_timeout_ms,
            });
        }
        Ok(())
    }
}
