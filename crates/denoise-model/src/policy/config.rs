//! Конфигурация порогов адаптивной политики шумодава (`Balanced / Quality / Eco`, `DN119`).

use serde::{Deserialize, Serialize};

/// Пресет порогов авто-политики видоискателя (`DN119`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoPolicyPreset {
    /// Сбалансированный профиль по умолчанию: вход `ISO ≤ 160` и тени `≤ 25 %` за `1,5 с`;
    /// выход `ISO ≥ 250` или тени `≥ 35 %` за `0,3 с`.
    #[default]
    Balanced,
    /// Приоритет максимальной чистоты: уходит в bypass только на самом ярком свету (`ISO ≤ 125`, тени `≤ 15 %`).
    Quality,
    /// Приоритет батареи: уходит в bypass раньше (`ISO ≤ 250`, тени `≤ 35 %`) с более короткой выдержкой.
    Eco,
}

/// Пороги двустороннего гистерезиса и времени удержания для одного пресета `AutoPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AutoPresetThresholds {
    /// Наибольший `ISO`, при котором разрешён вход в дневной bypass видоискателя.
    pub enter_max_iso: u32,
    /// Наименьший `ISO`, при котором видоискатель обязан вернуться к полному шумодаву.
    pub exit_min_iso: u32,
    /// Наибольшая доля плиток с глубокими тенями (`[0..1]`), при которой разрешён вход в bypass.
    pub enter_max_shadow_fraction: f32,
    /// Доля плиток с глубокими тенями (`[0..1]`), начиная с которой bypass выключается (защита контрового света).
    pub exit_min_shadow_fraction: f32,
    /// Сколько свет должен держаться подряд до входа в bypass, мс.
    pub enter_dwell_ms: u32,
    /// Сколько темнота/тени должны держаться до возврата шумодава, мс (быстрее входа).
    pub exit_dwell_ms: u32,
}

impl AutoPresetThresholds {
    /// Пороги пресета `Balanced` (умолчание `10c`, `DN119`).
    pub const fn balanced() -> Self {
        Self {
            enter_max_iso: 160,
            exit_min_iso: 250,
            enter_max_shadow_fraction: 0.25,
            exit_min_shadow_fraction: 0.35,
            enter_dwell_ms: 1_500,
            exit_dwell_ms: 300,
        }
    }

    /// Пороги пресета `Quality`.
    pub const fn quality() -> Self {
        Self {
            enter_max_iso: 125,
            exit_min_iso: 180,
            enter_max_shadow_fraction: 0.15,
            exit_min_shadow_fraction: 0.25,
            enter_dwell_ms: 2_000,
            exit_dwell_ms: 200,
        }
    }

    /// Пороги пресета `Eco`.
    pub const fn eco() -> Self {
        Self {
            enter_max_iso: 250,
            exit_min_iso: 360,
            enter_max_shadow_fraction: 0.35,
            exit_min_shadow_fraction: 0.45,
            enter_dwell_ms: 1_000,
            exit_dwell_ms: 400,
        }
    }

    /// Проверяет корректность и наличие зазора гистерезиса (иначе порог начнёт «мигать»).
    pub fn validate(&self, preset_name: &'static str) -> Result<(), PolicyConfigError> {
        if self.enter_max_iso == 0 {
            return Err(PolicyConfigError::Invalid {
                field: preset_name,
                reason: "enter_max_iso должен быть > 0".to_owned(),
            });
        }
        if self.enter_max_iso >= self.exit_min_iso {
            return Err(PolicyConfigError::Invalid {
                field: preset_name,
                reason: format!(
                    "нет гистерезиса по ISO: enter_max_iso ({}) >= exit_min_iso ({})",
                    self.enter_max_iso, self.exit_min_iso
                ),
            });
        }
        if !self.enter_max_shadow_fraction.is_finite()
            || !self.exit_min_shadow_fraction.is_finite()
            || !(0.0..=1.0).contains(&self.enter_max_shadow_fraction)
            || !(0.0..=1.0).contains(&self.exit_min_shadow_fraction)
        {
            return Err(PolicyConfigError::Invalid {
                field: preset_name,
                reason: "доли теней обязаны лежать в [0.0, 1.0]".to_owned(),
            });
        }
        if self.enter_max_shadow_fraction >= self.exit_min_shadow_fraction {
            return Err(PolicyConfigError::Invalid {
                field: preset_name,
                reason: format!(
                    "нет гистерезиса по теням: enter ({}) >= exit ({})",
                    self.enter_max_shadow_fraction, self.exit_min_shadow_fraction
                ),
            });
        }
        Ok(())
    }
}

impl Default for AutoPresetThresholds {
    fn default() -> Self {
        Self::balanced()
    }
}

/// Полная конфигурация адаптивной политики шумодава (живёт в конфиге рендера, без россыпи ползунков в UI).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DenoisePolicyConfig {
    /// Порог яркости плитки `Y_tile` (линейная шкала после виньетирования), ниже которого плитка считается
    /// глубокой тенью. По умолчанию `0.025` (согласовано с `shadow_level` пресета `06-bilateral-default.json`).
    pub shadow_tile_luminance: f32,
    /// Пороги для `AutoPolicyPreset::Balanced`.
    pub balanced: AutoPresetThresholds,
    /// Пороги для `AutoPolicyPreset::Quality`.
    pub quality: AutoPresetThresholds,
    /// Пороги для `AutoPolicyPreset::Eco`.
    pub eco: AutoPresetThresholds,
    /// Через сколько миллисекунд непрерывного дневного bypass освобождать VRAM `FusedDenoiser`, мс.
    pub vram_idle_release_ms: u32,
    /// На сколько миллисекунд уводить видоискатель в bypass при быстрой серии снимков (`StillBurst`), мс.
    pub burst_viewfinder_bypass_ms: u32,
}

impl Default for DenoisePolicyConfig {
    fn default() -> Self {
        Self {
            shadow_tile_luminance: 0.025,
            balanced: AutoPresetThresholds::balanced(),
            quality: AutoPresetThresholds::quality(),
            eco: AutoPresetThresholds::eco(),
            vram_idle_release_ms: 20_000,
            burst_viewfinder_bypass_ms: 1_500,
        }
    }
}

impl DenoisePolicyConfig {
    /// Возвращает пороги для выбранного пресета.
    pub const fn thresholds_for(&self, preset: AutoPolicyPreset) -> AutoPresetThresholds {
        match preset {
            AutoPolicyPreset::Balanced => self.balanced,
            AutoPolicyPreset::Quality => self.quality,
            AutoPolicyPreset::Eco => self.eco,
        }
    }

    /// Проверяет все пороги и интервалы политики.
    pub fn validate(&self) -> Result<(), PolicyConfigError> {
        if !self.shadow_tile_luminance.is_finite()
            || self.shadow_tile_luminance <= 0.0
            || self.shadow_tile_luminance >= 1.0
        {
            return Err(PolicyConfigError::Invalid {
                field: "shadow_tile_luminance",
                reason: "порог яркости тени должен лежать в (0.0, 1.0)".to_owned(),
            });
        }
        self.balanced.validate("balanced")?;
        self.quality.validate("quality")?;
        self.eco.validate("eco")?;
        if self.vram_idle_release_ms == 0 {
            return Err(PolicyConfigError::Invalid {
                field: "vram_idle_release_ms",
                reason: "время до освобождения VRAM должно быть > 0".to_owned(),
            });
        }
        if self.burst_viewfinder_bypass_ms == 0 {
            return Err(PolicyConfigError::Invalid {
                field: "burst_viewfinder_bypass_ms",
                reason: "время паузы превью в серии должно быть > 0".to_owned(),
            });
        }
        Ok(())
    }
}

/// Ошибка проверки конфигурации политики шумодава.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyConfigError {
    #[error("политика шумодава `{field}`: {reason}")]
    Invalid { field: &'static str, reason: String },
}
