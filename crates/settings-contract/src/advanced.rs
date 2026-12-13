//! Группа «Дополнительно».

use serde::{Deserialize, Serialize};

use crate::metering_period::MeteringPeriod;
use crate::quality::EncoderQuality;

/// Сила коррекции виньетирования объектива (решение 173).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadingStrength {
    /// Четверть.
    Quarter,
    /// Половина.
    Half,
    /// Три четверти.
    ThreeQuarters,
    /// Полная — умолчание.
    #[default]
    Full,
}

impl ShadingStrength {
    /// Доля полной коррекции (0..=1) для шейдера.
    pub const fn fraction(self) -> f32 {
        match self {
            Self::Quarter => 0.25,
            Self::Half => 0.5,
            Self::ThreeQuarters => 0.75,
            Self::Full => 1.0,
        }
    }
}

/// Коррекция виньетирования (lens shading).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensShadingSetting {
    /// Выключена.
    Off,
    /// Включена с силой.
    On(ShadingStrength),
}

impl Default for LensShadingSetting {
    /// Включена на полную (решение 173).
    fn default() -> Self {
        Self::On(ShadingStrength::Full)
    }
}

/// Кто замеряет экспозицию. `[ПРИМЕНЯЕТСЯ: при следующем запуске]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeteringOwner {
    /// Наш замер — умолчание (решение 63).
    #[default]
    Ours,
    /// Замер телефона.
    Phone,
}

/// Папка для снимков в общем хранилище. `[ПРИМЕНЯЕТСЯ: со следующего снимка]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaFolder {
    /// `DCIM/Camera` — вместе со снимками штатной камеры, умолчание.
    #[default]
    DcimCamera,
    /// `DCIM/Fasticamera`.
    DcimFasticamera,
    /// `Pictures/Fasticamera`.
    PicturesFasticamera,
}

impl MediaFolder {
    /// Относительный путь для MediaStore (`RELATIVE_PATH`).
    pub const fn relative_path(self) -> &'static str {
        match self {
            Self::DcimCamera => "DCIM/Camera",
            Self::DcimFasticamera => "DCIM/Fasticamera",
            Self::PicturesFasticamera => "Pictures/Fasticamera",
        }
    }
}

/// Группа «Дополнительно».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AdvancedSettings {
    /// Качество JPEG.
    pub jpeg_quality: EncoderQuality,
    /// Коррекция виньетирования.
    pub lens_shading: LensShadingSetting,
    /// Кто замеряет экспозицию.
    pub metering: MeteringOwner,
    /// Как часто наша автоматика замеряет яркость: каждый N-й кадр, N = 1…15 (FR39). Файл без поля берёт 4.
    pub metering_period: MeteringPeriod,
    /// Папка снимков.
    pub media_folder: MediaFolder,
}
