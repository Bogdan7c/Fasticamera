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
}

/// Как часть называется в имени файла.
impl fmt::Display for ConfigPart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AppSettings => formatter.write_str("app-settings"),
            Self::LaunchConfig => formatter.write_str("launch-config"),
            Self::Look => formatter.write_str("look"),
            Self::White => formatter.write_str("white"),
            Self::DeviceProfile { name } => write!(formatter, "device-profile-{}", name.as_str()),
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
}
