//! Снимок конфигурации в сцене: какие части бывают и под какими именами лежат.
//!
//! `raw-series` не знает, что внутри: для него это JSON-текст с контрольной суммой. Наполняет снимок
//! приложение (сессия `sim-05`), разворачивает — симулятор.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Имя профиля устройства: часть имени файла, поэтому только `a-z`, `0-9` и `-`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct ProfileName(String);

/// Имя профиля не годится как часть имени файла.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("имя профиля «{0}»: нужны только строчные латинские буквы, цифры и дефис")]
pub struct InvalidProfileName(String);

impl ProfileName {
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidProfileName> {
        let name = name.into();
        let is_safe = !name.is_empty()
            && name
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if is_safe {
            Ok(Self(name))
        } else {
            Err(InvalidProfileName(name))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Чтение идёт через [`ProfileName::new`]: имя из чужого файла не должно увести за пределы каталога.
impl<'de> Deserialize<'de> for ProfileName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Часть конфигурации, с которой шла запись.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "part")]
pub enum ConfigPart {
    /// Все настройки приложения.
    AppSettings,
    /// Конфиг запуска (флаги и значения по умолчанию, с которыми стартовало приложение).
    LaunchConfig,
    /// Значения вида картинки.
    Look,
    /// Белое, с которым шла запись: значение, происхождение, режим слежения и правило возврата (FR86). Для порта
    /// это вход, а не память: без него он получил бы другое белое на всю сцену.
    White,
    /// Профиль устройства: шум, движение, виньетирование и подобное.
    DeviceProfile { name: ProfileName },
    /// Версии (E138): ревизия сборки и номера версий форматов и алгоритмов, с которыми шла запись. Содержимое кладёт
    /// приложение, а этот crate его не разбирает; нужно оно порту, чтобы понять, чьими алгоритмами снята сцена.
    Versions,
}

/// Начало имени профиля устройства в имени части: за ним идёт [`ProfileName`].
const DEVICE_PROFILE_PREFIX: &str = "device-profile-";

/// Как часть называется в имени файла.
impl fmt::Display for ConfigPart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AppSettings => formatter.write_str("app-settings"),
            Self::LaunchConfig => formatter.write_str("launch-config"),
            Self::Look => formatter.write_str("look"),
            Self::White => formatter.write_str("white"),
            Self::DeviceProfile { name } => write!(formatter, "{DEVICE_PROFILE_PREFIX}{}", name.as_str()),
            Self::Versions => formatter.write_str("versions"),
        }
    }
}

impl ConfigPart {
    /// Часть по её имени в имени файла — обратное к [`fmt::Display`]; `None` — это не имя части. Нужно читателю
    /// сцены, оборванной сбоем: списка частей в её манифесте нет, и они находятся по именам файлов.
    pub(crate) fn from_display_name(name: &str) -> Option<Self> {
        match name {
            "app-settings" => Some(Self::AppSettings),
            "launch-config" => Some(Self::LaunchConfig),
            "look" => Some(Self::Look),
            "white" => Some(Self::White),
            "versions" => Some(Self::Versions),
            other => other
                .strip_prefix(DEVICE_PROFILE_PREFIX)
                .and_then(|profile| ProfileName::new(profile).ok())
                .map(|name| Self::DeviceProfile { name }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_name_cannot_leave_the_scene_directory() {
        for unsafe_name in ["", "../noise", "a/b", "Noise", "шум", "a.b"] {
            assert!(ProfileName::new(unsafe_name).is_err(), "«{unsafe_name}» принято");
            let text = serde_json::json!({"part": "device_profile", "name": unsafe_name}).to_string();
            assert!(
                serde_json::from_str::<ConfigPart>(&text).is_err(),
                "«{unsafe_name}» прочитано"
            );
        }
        assert!(ProfileName::new("camera-motion").is_ok());
    }

    /// Каждая часть называется в имени файла так, что по имени её находят обратно. Новый вариант перечисления не
    /// соберётся, пока его не добавят и сюда: `match` без «всего прочего».
    #[test]
    fn every_part_is_found_again_by_its_display_name() {
        let every_part = [
            ConfigPart::AppSettings,
            ConfigPart::LaunchConfig,
            ConfigPart::Look,
            ConfigPart::White,
            ConfigPart::DeviceProfile {
                name: ProfileName::new("camera-motion").unwrap(),
            },
            ConfigPart::Versions,
        ];
        for part in &every_part {
            match part {
                ConfigPart::AppSettings
                | ConfigPart::LaunchConfig
                | ConfigPart::Look
                | ConfigPart::White
                | ConfigPart::DeviceProfile { .. }
                | ConfigPart::Versions => {}
            }
            assert_eq!(ConfigPart::from_display_name(&part.to_string()).as_ref(), Some(part));
        }
        for not_a_part in [
            "",
            "config",
            "device-profile-",
            "device-profile-Шум",
            "versions-2",
            "Look",
        ] {
            assert_eq!(ConfigPart::from_display_name(not_a_part), None, "«{not_a_part}»");
        }
    }
}
