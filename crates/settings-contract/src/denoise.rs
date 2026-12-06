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

/// Сила базового шумодава (`DN124`): общая настройка для превью, видео и снимка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseStrengthSetting {
    /// Бережнее к мелкому зерну и фактуре.
    Light,
    /// Пресет по умолчанию (`06-bilateral-default.json`).
    #[default]
    Standard,
    /// Более глубокая очистка для тёмных сцен и теней.
    Strong,
}

impl DenoiseStrengthSetting {
    /// Все варианты в порядке показа в Настройках.
    pub const ALL: [Self; 3] = [Self::Light, Self::Standard, Self::Strong];
}

/// Политика включения слоёв шумодава (`DN113`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoisePolicySetting {
    /// Авто-политика: дневной bypass превью, разгрузка быстрой серии, полное одиночное фото (`DN118`).
    #[default]
    Auto,
    /// Ручное послойное управление без авто-переключений.
    Manual,
}

/// Пресет порогов авто-политики видоискателя (`DN119`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoDenoisePresetSetting {
    /// Сбалансированный профиль (`ISO ≤ 160`, тени `≤ 25 %`, удержание `1,5 с / 0,3 с`).
    #[default]
    Balanced,
    /// Максимальное качество (`ISO ≤ 125`, тени `≤ 15 %`).
    Quality,
    /// Максимальная экономия батареи (`ISO ≤ 250`, тени `≤ 35 %`).
    Eco,
}

/// Состояние отдельного слоя шумодава в ручном режиме (`DN113`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseLayerToggle {
    #[default]
    On,
    Off,
}

impl DenoiseLayerToggle {
    /// Включён ли слой.
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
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

/// Группа настроек шумодава (`DN114`, `DN119`, `DN121`): политика, режимы превью/фото и послойные тумблеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DenoiseSettings {
    /// Автоматическая политика или ручное управление слоями.
    pub policy: DenoisePolicySetting,
    /// Активный пресет порогов в режиме `Auto`.
    pub auto_preset: AutoDenoisePresetSetting,
    /// Активный режим шумодава для живого превью и видео.
    #[serde(alias = "mode")]
    pub preview_mode: DenoiseModeSetting,
    /// Активный режим шумодава для снимка (берётся в план с ближайшего кадра).
    pub photo_mode: DenoiseModeSetting,
    /// Общая сила шумодава (`Light / Standard / Strong`, решение `DN124`).
    pub strength: DenoiseStrengthSetting,
    /// Уточнять ли сдвиг кадров по картинке (имеет смысл, когда включён хотя бы один режим и временной слой).
    pub image_alignment: ImageAlignmentSetting,
    /// Ручной тумблер коррекции горячих/холодных пикселей (используется при `policy = Manual`).
    pub hot_pixels: DenoiseLayerToggle,
    /// Ручной тумблер временного слоя `Anchored CR5` (используется при `policy = Manual`).
    pub temporal: DenoiseLayerToggle,
    /// Ручной тумблер пространственного прохода (используется при `policy = Manual`).
    pub spatial: DenoiseLayerToggle,
}

impl Default for DenoiseSettings {
    fn default() -> Self {
        Self {
            policy: DenoisePolicySetting::Auto,
            auto_preset: AutoDenoisePresetSetting::Balanced,
            preview_mode: DenoiseModeSetting::ChromaOnly3x3,
            photo_mode: DenoiseModeSetting::Bilateral3x3,
            strength: DenoiseStrengthSetting::Standard,
            image_alignment: ImageAlignmentSetting::On,
            hot_pixels: DenoiseLayerToggle::On,
            temporal: DenoiseLayerToggle::On,
            spatial: DenoiseLayerToggle::On,
        }
    }
}

impl DenoiseSettings {
    /// Включён ли шумодав хотя бы в одном контуре (превью/видео или снимок).
    pub const fn any_mode_enabled(self) -> bool {
        self.preview_mode.is_enabled() || self.photo_mode.is_enabled()
    }

    /// Есть ли хотя бы один активный слой в ручном режиме (учитывает `any_mode_enabled` и 3 вычислительных слоя).
    pub const fn any_manual_layer_enabled(self) -> bool {
        self.hot_pixels.is_on() || self.temporal.is_on() || (self.spatial.is_on() && self.any_mode_enabled())
    }

    /// Актуальна ли настройка `Strength` в меню (видна в `Auto` и `Manual`, пока шумодав активен).
    pub const fn is_strength_relevant(self) -> bool {
        if !self.any_mode_enabled() {
            return false;
        }
        match self.policy {
            DenoisePolicySetting::Auto => true,
            DenoisePolicySetting::Manual => self.hot_pixels.is_on() || self.temporal.is_on() || self.spatial.is_on(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppSettings, ApplyMoment, SettingChange, SettingItem};

    #[test]
    fn defaults_match_dn114_and_dn104() {
        let settings = DenoiseSettings::default();
        assert_eq!(settings.policy, DenoisePolicySetting::Auto);
        assert_eq!(settings.auto_preset, AutoDenoisePresetSetting::Balanced);
        assert_eq!(settings.preview_mode, DenoiseModeSetting::ChromaOnly3x3);
        assert_eq!(settings.photo_mode, DenoiseModeSetting::Bilateral3x3);
        assert_eq!(settings.strength, DenoiseStrengthSetting::Standard);
        assert!(settings.is_strength_relevant());
        assert_eq!(settings.image_alignment, ImageAlignmentSetting::On);
        assert_eq!(settings.hot_pixels, DenoiseLayerToggle::On);
        assert_eq!(settings.temporal, DenoiseLayerToggle::On);
        assert_eq!(settings.spatial, DenoiseLayerToggle::On);
        assert!(settings.any_mode_enabled());
    }

    #[test]
    fn legacy_app_settings_and_old_single_mode_migrate_cleanly() {
        let decoded: AppSettings = serde_json::from_str("{}").expect("пустой JSON валиден по #[serde(default)]");
        assert_eq!(decoded.denoise, DenoiseSettings::default());

        let legacy_single: AppSettings =
            serde_json::from_str(r#"{"denoise":{"mode":"chroma_only","image_alignment":"off"}}"#)
                .expect("старый формат с одним полем mode совместим");
        assert_eq!(legacy_single.denoise.policy, DenoisePolicySetting::Auto);
        assert_eq!(legacy_single.denoise.auto_preset, AutoDenoisePresetSetting::Balanced);
        assert_eq!(legacy_single.denoise.preview_mode, DenoiseModeSetting::ChromaOnly5x5);
        assert_eq!(legacy_single.denoise.photo_mode, DenoiseModeSetting::Bilateral3x3);
        assert_eq!(legacy_single.denoise.strength, DenoiseStrengthSetting::Standard);
        assert_eq!(legacy_single.denoise.image_alignment, ImageAlignmentSetting::Off);
        assert_eq!(legacy_single.denoise.hot_pixels, DenoiseLayerToggle::On);

        assert_eq!(SettingItem::DenoisePolicy.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(SettingItem::DenoiseAutoPreset.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(SettingItem::DenoisePreviewMode.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(SettingItem::DenoisePhotoMode.apply_moment(), ApplyMoment::NextShot);
        assert_eq!(SettingItem::DenoiseStrength.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(
            SettingItem::DenoiseImageAlignment.apply_moment(),
            ApplyMoment::Immediately
        );
        assert_eq!(SettingItem::DenoiseHotPixels.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(SettingItem::DenoiseTemporal.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(SettingItem::DenoiseSpatial.apply_moment(), ApplyMoment::Immediately);
        assert_eq!(
            SettingChange::DenoisePolicy(DenoisePolicySetting::Manual).item(),
            SettingItem::DenoisePolicy
        );
        assert_eq!(
            SettingChange::DenoiseAutoPreset(AutoDenoisePresetSetting::Eco).item(),
            SettingItem::DenoiseAutoPreset
        );
        assert_eq!(
            SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly5x5).item(),
            SettingItem::DenoisePreviewMode
        );
        assert_eq!(
            SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral5x5).item(),
            SettingItem::DenoisePhotoMode
        );
        assert_eq!(
            SettingChange::DenoiseStrength(DenoiseStrengthSetting::Strong).item(),
            SettingItem::DenoiseStrength
        );

        let mut relevance = DenoiseSettings::default();
        assert!(relevance.is_strength_relevant());
        relevance.preview_mode = DenoiseModeSetting::Off;
        assert!(relevance.is_strength_relevant());
        relevance.photo_mode = DenoiseModeSetting::Off;
        assert!(!relevance.is_strength_relevant());
        relevance.preview_mode = DenoiseModeSetting::ChromaOnly3x3;
        relevance.policy = DenoisePolicySetting::Manual;
        assert!(relevance.is_strength_relevant());
        relevance.hot_pixels = DenoiseLayerToggle::Off;
        relevance.temporal = DenoiseLayerToggle::Off;
        relevance.spatial = DenoiseLayerToggle::Off;
        assert!(!relevance.is_strength_relevant());
    }
}
