//! Память шумодава для разгона сцены: самый длинный предел накопления среди всех сил из вшитого банка пресетов.
//!
//! Банк пресетов тот же, что получает рендер (`denoise_profiles`), поэтому разгон сцены следует за настоящими
//! пресетами, а не за числом, продублированным в конфиге.

use denoise_model::{DenoisePresetBank, DenoiseStrength};

use crate::scene_recording::{DenoiseMemory, SceneDenoiseMemorySource, WarmUpError};

/// Память шумодава, посчитанная по банку пресетов один раз при сборке (банк после запуска не меняется).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresetBankDenoiseMemory {
    longest: DenoiseMemory,
}

impl PresetBankDenoiseMemory {
    /// Берёт максимум `accumulation_limit` по ВСЕМ силам: автоматическая политика может сменить силу посреди сцены,
    /// и разгон должен покрыть худший случай. Дробный предел округляется вверх (см. [`DenoiseMemory`]).
    pub fn from_bank(presets: &DenoisePresetBank) -> Result<Self, WarmUpError> {
        let mut longest: Option<DenoiseMemory> = None;
        for strength in DenoiseStrength::ALL {
            let limit = presets.preset(strength).temporal_params.limit.frames();
            let memory = DenoiseMemory::from_limit_frames(limit)?;
            longest = Some(longest.map_or(memory, |known| known.max(memory)));
        }
        // Три силы в `ALL` всегда есть; `None` здесь — нарушение этого инварианта, а не данные.
        Ok(Self {
            longest: longest.unwrap_or_else(|| unreachable!("у шумодава три силы")),
        })
    }
}

impl SceneDenoiseMemorySource for PresetBankDenoiseMemory {
    fn longest_memory(&self) -> DenoiseMemory {
        self.longest
    }
}

#[cfg(test)]
mod tests {
    use denoise_model::DenoisePresetBank;
    use denoise_model::params::AccumulationLimit;
    use denoise_model::preset::DenoisePreset;

    use super::*;
    use crate::denoise_profiles::embedded_denoise_runtime;
    use crate::device_config::DeviceConfig;

    fn preset_with_limit(frames: f32) -> DenoisePreset {
        let mut preset = DenoisePreset::default();
        preset.temporal_params.limit = AccumulationLimit::new(frames).expect("предел допустим");
        preset
    }

    #[test]
    fn embedded_presets_give_the_strong_strength_memory_of_24_frames() {
        // Вшитые пресеты: light 12, standard 16, strong 24 (device-profiles/denoise/*.json).
        let runtime = embedded_denoise_runtime(&DeviceConfig::default(), None).expect("вшитые профили валидны");
        let memory = PresetBankDenoiseMemory::from_bank(&runtime.presets).expect("память считается");
        assert_eq!(memory.longest_memory().frames(), 24);
    }

    #[test]
    fn a_fractional_limit_rounds_up_and_a_longer_limit_gives_a_longer_memory() {
        let fractional = DenoisePresetBank::uniform(preset_with_limit(12.2));
        let memory = PresetBankDenoiseMemory::from_bank(&fractional).expect("память считается");
        assert_eq!(memory.longest_memory().frames(), 13);

        let longer = DenoisePresetBank::uniform(preset_with_limit(30.0));
        let longer_memory = PresetBankDenoiseMemory::from_bank(&longer).expect("память считается");
        assert_eq!(longer_memory.longest_memory().frames(), 30);
    }
}
