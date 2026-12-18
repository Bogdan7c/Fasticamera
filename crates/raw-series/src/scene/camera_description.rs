//! Описание камеры целиком (E97): всё, что платформа знает о камере, один раз на сцену.
//!
//! Для формата это непрозрачные байты в раскладке, описанной в `FORMAT.md` («капля»); хозяин раскладки —
//! `camera-contract`. Здесь — только имя файла, запись в манифесте и проверка суммы.

use serde::{Deserialize, Serialize};

use crate::sealed_json::Checksum;

/// Сколько символов в имени камеры.
const MAX_CAMERA_NAME_CHARS: usize = 64;

/// Имя камеры как в системе («0», «2», «3»): часть имени файла, поэтому только латинские буквы, цифры, `-`, `_`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct CameraName(String);

/// Имя камеры не годится как часть имени файла.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("имя камеры «{0}»: нужны от 1 до 64 латинских букв, цифр, «-» или «_»")]
pub struct InvalidCameraName(String);

impl CameraName {
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidCameraName> {
        let name = name.into();
        let is_safe = !name.is_empty()
            && name.len() <= MAX_CAMERA_NAME_CHARS
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if is_safe {
            Ok(Self(name))
        } else {
            Err(InvalidCameraName(name))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CameraName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Чтение идёт через [`CameraName::new`]: имя из чужого манифеста не должно увести за пределы каталога.
impl<'de> Deserialize<'de> for CameraName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Строка манифеста об описании камеры.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraDescriptionFile {
    pub camera: CameraName,
    /// Файл в каталоге сцены.
    pub file: String,
    pub bytes: u64,
    pub crc32c: Checksum,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_name_cannot_leave_the_scene_directory() {
        for unsafe_name in ["", "../2", "a/b", "a b", "камера", "a.b", &"x".repeat(65)] {
            assert!(CameraName::new(unsafe_name).is_err(), "«{unsafe_name}» принято");
            assert!(
                serde_json::from_value::<CameraName>(serde_json::json!(unsafe_name)).is_err(),
                "«{unsafe_name}» прочитано"
            );
        }
        assert!(CameraName::new("2").is_ok());
        assert!(CameraName::new("Cam_1-wide").is_ok());
    }
}
