//! Настройки шумодава видоискателя (сессия 09, решения DN102–DN104).

use serde::{Deserialize, Serialize};

/// Режим шумодава на живом видоискателе (переключается на ходу, решение DN103).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseModeSetting {
    /// Шумодав выключен: ноль байт GPU-памяти, гироскоп и пирамиды не работают.
    Off,
    /// Продуктовый режим по умолчанию (DN102): HotPixels + Anchored CR5 + Bilateral 5×5.
    #[default]
    Bilateral5x5,
    /// Облегчённый пространственный проход (5×5 по цветности в половину разрешения, яркость не тронута).
    ChromaOnly,
}

/// Совмещение по картинке вдобавок к гироскопу (решение DN104).
///
/// При `Off` (только гироскоп) пирамиды `motion-vulkan` не создаются вовсе (`0` мс GPU и `0` байт VRAM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageAlignmentSetting {
    /// Гироскоп + уточнение по картинке — умолчание.
    #[default]
    On,
    /// Только гироскоп.
    Off,
}

/// Группа настроек шумодава видоискателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DenoiseSettings {
    /// Активный режим шумодава.
    pub mode: DenoiseModeSetting,
    /// Уточнять ли сдвиг кадров по картинке (имеет смысл, когда `mode != Off`).
    pub image_alignment: ImageAlignmentSetting,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppSettings, ApplyMoment, SettingChange, SettingItem};

    #[test]
    fn defaults_match_dn102_and_dn104() {
        let settings = DenoiseSettings::default();
        assert_eq!(settings.mode, DenoiseModeSetting::Bilateral5x5);
        assert_eq!(settings.image_alignment, ImageAlignmentSetting::On);
    }

    #[test]
    fn legacy_app_settings_without_denoise_section_defaults_to_bilateral_and_on() {
        let decoded: AppSettings = serde_json::from_str("{}").expect("пустой JSON валиден по #[serde(default)]");
        assert_eq!(decoded.denoise, DenoiseSettings::default());
        assert_eq!(SettingItem::DenoiseMode.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(
            SettingItem::DenoiseImageAlignment.apply_moment(),
            ApplyMoment::Immediately
        );
        assert_eq!(
            SettingChange::DenoiseMode(DenoiseModeSetting::ChromaOnly).item(),
            SettingItem::DenoiseMode
        );
        assert_eq!(
            SettingChange::DenoiseImageAlignment(ImageAlignmentSetting::Off).item(),
            SettingItem::DenoiseImageAlignment
        );
    }
}
