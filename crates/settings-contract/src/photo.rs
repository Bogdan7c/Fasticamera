//! Настройки снимка: формат, качество HEIF, зеркало фронтальной камеры.

use serde::{Deserialize, Serialize};

use crate::quality::EncoderQuality;

/// Формат готового снимка. `[ПРИМЕНЯЕТСЯ: со следующего снимка]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoFormat {
    /// HEIF — умолчание (решение 11).
    #[default]
    Heif,
    /// JPEG — для совместимости.
    Jpeg,
}

/// Зеркалить ли снимок фронтальной камеры (решения 115, 352). Предпросмотр у фронталки зеркальный всегда.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontMirror {
    /// Как с сенсора: снимок не зеркалится (поведение до 16, поэтому умолчание).
    #[default]
    AsSensor,
    /// Как в видоискателе: снимок зеркалится (привычка владельцев iPhone).
    LikePreview,
}

/// Режим записи DNG (решение DN9 плана `denoise`): нетронутый кадр сенсора или очищенная мозаика.
/// `[ПРИМЕНЯЕТСЯ: со следующего снимка]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DngModeSetting {
    /// Нетронутый сырой кадр сенсора как снят (умолчание DN9).
    #[default]
    Untouched,
    /// Мозаика после базового шумодава (`NoiseReductionApplied = 1/1`, без сенсорного `NoiseProfile`).
    Cleaned,
}

/// Группа «Фото».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PhotoSettings {
    /// Формат снимка.
    pub format: PhotoFormat,
    /// Качество HEIF (решение 148: число подбирает владелец в 16x).
    pub heif_quality: EncoderQuality,
    /// Зеркало фронтальной камеры.
    pub mirror_front: FrontMirror,
    /// Вид сырого файла DNG (`DN9`): нетронутый или очищенный шумодавом.
    pub dng_mode: DngModeSetting,
}
