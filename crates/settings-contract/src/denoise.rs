//! Настройки шумодава (сессии 09–10a, решения DN102–DN104, DN114).

use serde::{Deserialize, Serialize};

/// Режим пространственной чистки шумодава (переключается вживую для превью/видео и с ближайшего кадра для фото).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DenoiseModeSetting {
    /// Шумодав выключен: ноль байт GPU-памяти, гироскоп и пирамиды не работают.
    #[serde(rename = "off")]
    Off,
    /// Хроматический фильтр 3×3 в полразрешения — лёгкий режим по умолчанию для превью и видео (`DN114`).
    #[default]
    #[serde(rename = "chroma_only_3x3", alias = "chroma_3x3")]
    ChromaOnly3x3,
    /// Двусторонний фильтр 3×3 — режим по умолчанию для фото (`DN114`).
    #[serde(rename = "bilateral_3x3")]
    Bilateral3x3,
    /// Усиленный хроматический фильтр 5×5 в полразрешения (яркость не тронута).
    #[serde(rename = "chroma_only_5x5", alias = "chroma_only", alias = "chroma_5x5")]
    ChromaOnly5x5,
    /// Полный двусторонний фильтр 5×5 (тяжёлый режим для ночного/сложного кадра).
    #[serde(rename = "bilateral_5x5", alias = "bilateral5x5")]
    Bilateral5x5,
}

impl DenoiseModeSetting {
    /// Все варианты в порядке показа в Настройках.
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::ChromaOnly3x3,
        Self::Bilateral3x3,
        Self::ChromaOnly5x5,
        Self::Bilateral5x5,
    ];

    /// Включён ли шумодав.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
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

/// Группа настроек шумодава (`DN114`): раздельные режимы превью/видео и снимка + совмещение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DenoiseSettings {
    /// Активный режим шумодава для живого превью и видео.
    #[serde(alias = "mode")]
    pub preview_mode: DenoiseModeSetting,
    /// Активный режим шумодава для снимка (берётся в план с ближайшего кадра).
    pub photo_mode: DenoiseModeSetting,
    /// Уточнять ли сдвиг кадров по картинке (имеет смысл, когда включён хотя бы один режим).
    pub image_alignment: ImageAlignmentSetting,
}

impl Default for DenoiseSettings {
    fn default() -> Self {
        Self {
            preview_mode: DenoiseModeSetting::ChromaOnly3x3,
            photo_mode: DenoiseModeSetting::Bilateral3x3,
            image_alignment: ImageAlignmentSetting::On,
        }
    }
}

impl DenoiseSettings {
    /// Включён ли шумодав хотя бы в одном контуре (превью/видео или снимок).
    pub const fn any_mode_enabled(self) -> bool {
        self.preview_mode.is_enabled() || self.photo_mode.is_enabled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppSettings, ApplyMoment, SettingChange, SettingItem};

    #[test]
    fn defaults_match_dn114_and_dn104() {
        let settings = DenoiseSettings::default();
        assert_eq!(settings.preview_mode, DenoiseModeSetting::ChromaOnly3x3);
        assert_eq!(settings.photo_mode, DenoiseModeSetting::Bilateral3x3);
        assert_eq!(settings.image_alignment, ImageAlignmentSetting::On);
        assert!(settings.any_mode_enabled());
    }

    #[test]
    fn legacy_app_settings_and_old_single_mode_migrate_cleanly() {
        let decoded: AppSettings = serde_json::from_str("{}").expect("пустой JSON валиден по #[serde(default)]");
        assert_eq!(decoded.denoise, DenoiseSettings::default());

        let legacy_single: AppSettings =
            serde_json::from_str(r#"{"denoise":{"mode":"chroma_only","image_alignment":"off"}}"#)
                .expect("старый формат с одним полем mode совместим");
        assert_eq!(legacy_single.denoise.preview_mode, DenoiseModeSetting::ChromaOnly5x5);
        assert_eq!(legacy_single.denoise.photo_mode, DenoiseModeSetting::Bilateral3x3);
        assert_eq!(legacy_single.denoise.image_alignment, ImageAlignmentSetting::Off);

        assert_eq!(SettingItem::DenoisePreviewMode.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(SettingItem::DenoisePhotoMode.apply_moment(), ApplyMoment::NextShot);
        assert_eq!(
            SettingItem::DenoiseImageAlignment.apply_moment(),
            ApplyMoment::Immediately
        );
        assert_eq!(
            SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly5x5).item(),
            SettingItem::DenoisePreviewMode
        );
        assert_eq!(
            SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral5x5).item(),
            SettingItem::DenoisePhotoMode
        );
    }
}
