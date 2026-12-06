//! Конфигурация продуктового шумодава видоискателя (сессии `09`, `10a`, `10c`, решения `DN102`–`DN105`, `DN114`, `DN118`–`DN121`).

pub use denoise_model::{AutoPolicyPreset, DenoisePolicyConfig, DenoiseStrength, PolicyConfigError};
use denoise_model::{DenoisePolicyMode, LayerState, ManualDenoiseLayers};
use serde::{Deserialize, Serialize};

/// Режим шумодава живого видоискателя (переключается на ходу без перезапуска потока).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewfinderDenoiseMode {
    /// Шумодав выключен: работает чистый `ViewfinderFrontPass` без выделения памяти шумодава и пирамид.
    Off,
    /// Полный двусторонний фильтр (`HotPixels + Anchored CR5 + Bilateral 5×5`).
    Bilateral5x5,
    /// Усиленный хроматический режим (`HotPixels + Anchored CR5 + ChromaOnlyHalfRes 5×5`).
    ChromaOnlyHalfRes,
    /// Облегчённый двусторонний фильтр (`HotPixels + Anchored CR5 + Bilateral 3×3`).
    Bilateral3x3,
    /// Продуктовый режим по умолчанию (`DN114`): `HotPixels + Anchored CR5 + ChromaOnlyHalfRes 3×3`.
    #[default]
    ChromaOnlyHalfRes3x3,
}

impl ViewfinderDenoiseMode {
    /// Включён ли шумодав.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Политика оценки движения между кадрами видоискателя (`DN104`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewfinderDenoiseAlignment {
    /// Гироскоп как подсказка + уточнение по пирамиде яркости на GPU (`LiveAlignmentSession`, 2 МБ).
    #[default]
    GyroAndImage,
    /// Только гироскоп (`camera-motion::gyro`): 0 МБ пирамид и 0 мс совмещения на GPU.
    GyroOnly,
}

/// Состояние отдельного слоя шумодава в конфигурации и командах видоискателя (`DN113`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewfinderDenoiseLayerToggle {
    #[default]
    On,
    Off,
}

impl ViewfinderDenoiseLayerToggle {
    /// Включён ли слой.
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    /// Переводит в тип состояния слоя `denoise-model`.
    pub const fn layer_state(self) -> LayerState {
        match self {
            Self::On => LayerState::Enabled,
            Self::Off => LayerState::Disabled,
        }
    }
}

/// Набор ручных тумблеров 4 слоёв для режима `Manual` (`DN113`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ViewfinderDenoiseManualLayers {
    pub hot_pixels: ViewfinderDenoiseLayerToggle,
    pub temporal: ViewfinderDenoiseLayerToggle,
    pub alignment: ViewfinderDenoiseLayerToggle,
    pub spatial: ViewfinderDenoiseLayerToggle,
}

impl ViewfinderDenoiseManualLayers {
    /// Все четыре слоя включены.
    pub const ALL_ON: Self = Self {
        hot_pixels: ViewfinderDenoiseLayerToggle::On,
        temporal: ViewfinderDenoiseLayerToggle::On,
        alignment: ViewfinderDenoiseLayerToggle::On,
        spatial: ViewfinderDenoiseLayerToggle::On,
    };

    /// Все четыре слоя выключены.
    pub const ALL_OFF: Self = Self {
        hot_pixels: ViewfinderDenoiseLayerToggle::Off,
        temporal: ViewfinderDenoiseLayerToggle::Off,
        alignment: ViewfinderDenoiseLayerToggle::Off,
        spatial: ViewfinderDenoiseLayerToggle::Off,
    };
}

impl Default for ViewfinderDenoiseManualLayers {
    fn default() -> Self {
        Self::ALL_ON
    }
}

/// Политика шумодава видоискателя (`Auto` с пресетом или `Manual` с ручными слоями).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViewfinderDenoisePolicy {
    Auto { preset: AutoPolicyPreset },
    Manual { layers: ViewfinderDenoiseManualLayers },
}

impl Default for ViewfinderDenoisePolicy {
    fn default() -> Self {
        Self::Auto {
            preset: AutoPolicyPreset::Balanced,
        }
    }
}

impl ViewfinderDenoisePolicy {
    /// Переводит политику в модель `denoise-model`.
    pub const fn to_model(self) -> DenoisePolicyMode {
        match self {
            Self::Auto { preset } => DenoisePolicyMode::Auto(preset),
            Self::Manual { layers } => DenoisePolicyMode::Manual(ManualDenoiseLayers {
                hot_pixels: layers.hot_pixels.layer_state(),
                temporal: layers.temporal.layer_state(),
                alignment: layers.alignment.layer_state(),
                spatial: layers.spatial.layer_state(),
            }),
        }
    }
}

/// Стартовая конфигурация шумодава видоискателя в секции `viewfinder.denoise`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ViewfinderDenoiseConfig {
    /// Режим шумодава при старте.
    pub mode: ViewfinderDenoiseMode,
    /// Режим выравнивания при старте.
    pub alignment: ViewfinderDenoiseAlignment,
    /// Политика шумодава при старте (`Auto` / `Manual`).
    pub policy: ViewfinderDenoisePolicy,
    /// Общая сила базового шумодава (`Light / Standard / Strong`, решение `DN124`).
    pub strength: DenoiseStrength,
    /// Пороги ISO, теней, удержания и освобождения VRAM для авто-политики.
    pub policy_thresholds: DenoisePolicyConfig,
}

impl ViewfinderDenoiseConfig {
    /// Проверяет пороги политики шумодава.
    pub fn validate(&self) -> Result<(), PolicyConfigError> {
        self.policy_thresholds.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_dn114_dn104_and_dn119() {
        let cfg = ViewfinderDenoiseConfig::default();
        assert_eq!(cfg.mode, ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3);
        assert_eq!(cfg.alignment, ViewfinderDenoiseAlignment::GyroAndImage);
        assert_eq!(cfg.strength, DenoiseStrength::Standard);
        assert_eq!(
            cfg.policy,
            ViewfinderDenoisePolicy::Auto {
                preset: AutoPolicyPreset::Balanced
            }
        );
        assert!(cfg.validate().is_ok());
        assert!(cfg.mode.is_enabled());
        assert!(!ViewfinderDenoiseMode::Off.is_enabled());
    }
}
