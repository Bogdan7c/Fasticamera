//! Сила базового шумодава (`Light / Standard / Strong`, `DN124`) и тройка согласованных пресетов (`DN15`).
//!
//! Переключение силы в продукте выбирает один из трёх заранее загруженных пресетов, не меняя форму
//! памяти (`Anchored`) и выборку истории (`CatmullRom`), поэтому пайплайны GPU не пересобираются.

use serde::{Deserialize, Serialize};

use crate::memory_form::MemoryForm;
use crate::params::HistorySampler;
use crate::preset::{DenoisePreset, DenoisePresetError};

/// Пользовательский выбор силы базового шумодава (`DN124`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseStrength {
    /// Бережнее к мелкому зерну и фактуре.
    Light,
    /// Пресет по умолчанию (`06-bilateral-default.json`).
    #[default]
    Standard,
    /// Более глубокая очистка для тёмных сцен и теней.
    Strong,
}

impl DenoiseStrength {
    /// Все уровни силы по возрастанию подавления.
    pub const ALL: [Self; 3] = [Self::Light, Self::Standard, Self::Strong];

    /// Стабильное машинное имя для отчётов и логов.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Strong => "strong",
        }
    }
}

/// Ошибка загрузки или проверки согласованности тройки пресетов силы.
#[derive(Debug, thiserror::Error)]
pub enum DenoisePresetBankError {
    /// Один из JSON-пресетов не прошёл разбор или проверку диапазонов ручек.
    #[error("пресет силы `{strength:?}`: {source}")]
    Preset {
        strength: DenoiseStrength,
        #[source]
        source: DenoisePresetError,
    },
    /// Живое переключение силы не меняет форму памяти — все пресеты обязаны использовать `Anchored`.
    #[error("пресет силы `{strength:?}`: форма памяти `{found:?}`, ожидалась `Anchored`")]
    IncompatibleMemoryForm {
        strength: DenoiseStrength,
        found: MemoryForm,
    },
    /// Живое переключение силы не пересобирает шейдеры — все пресеты обязаны использовать `CatmullRom`.
    #[error("пресет силы `{strength:?}`: выборка истории `{found:?}`, ожидалась `CatmullRom`")]
    IncompatibleSampler {
        strength: DenoiseStrength,
        found: HistorySampler,
    },
}

/// Тройка валидированных пресетов для уровней `Light`, `Standard` и `Strong`.
#[derive(Debug, Clone, PartialEq)]
pub struct DenoisePresetBank {
    light: DenoisePreset,
    standard: DenoisePreset,
    strong: DenoisePreset,
}

impl Default for DenoisePresetBank {
    fn default() -> Self {
        Self::uniform(DenoisePreset::default())
    }
}

impl DenoisePresetBank {
    /// Собирает банк, в котором все три уровня используют один пресет (для тестов и заглушек).
    pub fn uniform(preset: DenoisePreset) -> Self {
        Self {
            light: preset.clone(),
            standard: preset.clone(),
            strong: preset,
        }
    }

    /// Разбирает и проверяет все три JSON-пресета (`DN15`), гарантируя совместимость живого переключения.
    pub fn from_json(light_json: &str, standard_json: &str, strong_json: &str) -> Result<Self, DenoisePresetBankError> {
        let light = parse_compatible(DenoiseStrength::Light, light_json)?;
        let standard = parse_compatible(DenoiseStrength::Standard, standard_json)?;
        let strong = parse_compatible(DenoiseStrength::Strong, strong_json)?;
        Ok(Self {
            light,
            standard,
            strong,
        })
    }

    /// Возвращает пресет для выбранной силы шумодава.
    pub const fn preset(&self, strength: DenoiseStrength) -> &DenoisePreset {
        match strength {
            DenoiseStrength::Light => &self.light,
            DenoiseStrength::Standard => &self.standard,
            DenoiseStrength::Strong => &self.strong,
        }
    }
}

fn parse_compatible(strength: DenoiseStrength, json: &str) -> Result<DenoisePreset, DenoisePresetBankError> {
    let preset =
        DenoisePreset::from_json(json).map_err(|source| DenoisePresetBankError::Preset { strength, source })?;
    if preset.memory_form != MemoryForm::Anchored {
        return Err(DenoisePresetBankError::IncompatibleMemoryForm {
            strength,
            found: preset.memory_form,
        });
    }
    if preset.temporal_params.sampler != HistorySampler::CatmullRom {
        return Err(DenoisePresetBankError::IncompatibleSampler {
            strength,
            found: preset.temporal_params.sampler,
        });
    }
    Ok(preset)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use camera_contract::frame_passport::FrameSequence;
    use camera_contract::geometry::PixelSize;
    use camera_contract::ids::CameraId;
    use camera_motion::{StreamEpoch, StreamKey};
    use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

    use super::*;
    use crate::alignment::FrameAlignment;
    use crate::anchored::{AlignmentReference, AnchorFrameTracker, AnchoredMemory};
    use crate::driver::FrameInput;
    use crate::exposure::FrameExposure;
    use crate::fused_reference::{FusedReferenceConfig, FusedSpatialMode, run_fused_reference_frame};
    use crate::ledger::{FrameFacts, MemoryLedger};
    use crate::noise_thresholds::NoiseThresholds;
    use crate::plane::{BayerLayout, ClipPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};

    const REPO_LIGHT_JSON: &str = include_str!("../../../device-profiles/denoise/11-strength-light.json");
    const REPO_STANDARD_JSON: &str = include_str!("../../../device-profiles/denoise/06-bilateral-default.json");
    const REPO_STRONG_JSON: &str = include_str!("../../../device-profiles/denoise/11-strength-strong.json");

    fn deterministic_gauss(state: &mut u64) -> f64 {
        let mut next = || -> f64 {
            *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = *state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            ((z >> 11) as f64 + 1.0) / (1u64 << 53) as f64
        };
        let (u1, u2) = (next(), next());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    fn run_six_noisy_frames(preset: &DenoisePreset, spatial_mode: FusedSpatialMode) -> (f64, f64, f64, Vec<f32>) {
        let geom = PlaneGeometry::new(
            PixelSize::new(32, 32),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Bggr,
        )
        .unwrap();
        let gains = GainPlane::new(geom, &vec![1.5_f32; geom.sample_count()]).unwrap();
        let clip = ClipPlane::new(geom, &vec![1.0_f32; geom.sample_count()]).unwrap();
        let model = NoiseModel::from_channels([
            ChannelNoise {
                shot: 1.0e-3,
                read: 4.0e-5,
            },
            ChannelNoise {
                shot: 1.0e-3,
                read: 4.0e-5,
            },
            ChannelNoise {
                shot: 1.0e-3,
                read: 4.0e-5,
            },
            ChannelNoise {
                shot: 1.0e-3,
                read: 4.0e-5,
            },
        ])
        .unwrap();
        let noise = NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        });
        let stream = StreamKey {
            camera: CameraId::new("0").unwrap(),
            epoch: StreamEpoch(1),
        };
        let mut ledger = MemoryLedger::new();
        let mut tracker = AnchorFrameTracker::new();
        let mut memory: Option<AnchoredMemory> = None;
        let mut rng = 0x7711_u64;
        let mut last_out = None;
        let mut input_std_sum = 0.0_f64;

        for seq in 1..=6u64 {
            // Линейный ноль с шумом (SignedBelowBlack) + слабый цветовой тинт для проверки ChromaOnly.
            let raw_vals: Vec<f32> = (0..geom.sample_count())
                .map(|_| 0.01_f32 * deterministic_gauss(&mut rng) as f32)
                .collect();
            let mean_in: f64 = raw_vals.iter().map(|&v| f64::from(v)).sum::<f64>() / raw_vals.len() as f64;
            let var_in: f64 =
                raw_vals.iter().map(|&v| (f64::from(v) - mean_in).powi(2)).sum::<f64>() / raw_vals.len() as f64;
            input_std_sum += var_in.sqrt();

            let mosaic = MosaicPlane::new(geom, raw_vals).unwrap();
            let alignment = FrameAlignment::AssumedStatic;
            let facts = FrameFacts {
                stream: &stream,
                sequence: FrameSequence(seq),
                noise: &noise,
                alignment: &alignment,
                exposure: FrameExposure::from_result(Duration::from_millis(10), 400),
            };
            let decision = ledger.decide(&facts, preset.temporal_params.alignment_tolerance);
            let res = run_fused_reference_frame(
                &FrameInput {
                    mosaic: &mosaic,
                    gains: &gains,
                    clip: &clip,
                },
                &noise,
                memory.as_ref(),
                &mut tracker,
                &decision,
                AlignmentReference::AnchorFrame,
                &FusedReferenceConfig {
                    spatial_mode,
                    hot_enabled: preset.hot_pixels_enabled,
                    hot_params: &preset.hot_pixels,
                    static_map: None,
                    temporal_knobs: &preset.temporal_knobs,
                    temporal_params: &preset.temporal_params,
                    spatial_params: &preset.spatial_params,
                    quantize_f16: true,
                },
            )
            .unwrap();
            memory = Some(res.memory);
            last_out = Some((mean_in, res.output));
        }
        let (mean_in, out) = last_out.unwrap();
        let vals = out.values().to_vec();
        let mean_out: f64 = vals.iter().map(|&v| f64::from(v)).sum::<f64>() / vals.len() as f64;
        let var_out: f64 = vals.iter().map(|&v| (f64::from(v) - mean_out).powi(2)).sum::<f64>() / vals.len() as f64;
        (input_std_sum / 6.0, var_out.sqrt(), mean_out - mean_in, vals)
    }

    #[test]
    fn repo_strength_presets_parse_share_memory_contract_and_keep_standard_unchanged() {
        let bank = DenoisePresetBank::from_json(REPO_LIGHT_JSON, REPO_STANDARD_JSON, REPO_STRONG_JSON)
            .expect("все три пресета силы валидны");
        let light = bank.preset(DenoiseStrength::Light);
        let standard = bank.preset(DenoiseStrength::Standard);
        let strong = bank.preset(DenoiseStrength::Strong);

        assert_eq!(standard, &DenoisePreset::default());
        assert_ne!(light, standard);
        assert_ne!(standard, strong);
        assert_ne!(light, strong);
        for strength in DenoiseStrength::ALL {
            let p = bank.preset(strength);
            assert_eq!(p.memory_form, MemoryForm::Anchored);
            assert_eq!(p.temporal_params.sampler, HistorySampler::CatmullRom);
        }
    }

    fn cell_chroma_std(vals: &[f32], width: usize, height: usize) -> f64 {
        let mut diffs = Vec::with_capacity((width / 2) * (height / 2) * 2);
        // Раскладка BGGR: (0,0)=B, (1,0)=G1, (0,1)=G2, (1,1)=R.
        for cy in 0..(height / 2) {
            for cx in 0..(width / 2) {
                let y = cy * 2;
                let x = cx * 2;
                let b = f64::from(vals[y * width + x]);
                let g1 = f64::from(vals[y * width + x + 1]);
                let g2 = f64::from(vals[(y + 1) * width + x]);
                let r = f64::from(vals[(y + 1) * width + x + 1]);
                let g = 0.5 * (g1 + g2);
                diffs.push(r - g);
                diffs.push(b - g);
            }
        }
        let mean = diffs.iter().sum::<f64>() / diffs.len() as f64;
        let var = diffs.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / diffs.len() as f64;
        var.sqrt()
    }

    #[test]
    fn cpu_reference_strengths_reduce_noise_monotonically_without_shadow_bias() {
        let bank = DenoisePresetBank::from_json(REPO_LIGHT_JSON, REPO_STANDARD_JSON, REPO_STRONG_JSON).unwrap();

        for mode in [FusedSpatialMode::Bilateral3x3, FusedSpatialMode::Bilateral5x5] {
            let (in_l, std_l, bias_l, _) = run_six_noisy_frames(bank.preset(DenoiseStrength::Light), mode);
            let (in_s, std_s, bias_s, _) = run_six_noisy_frames(bank.preset(DenoiseStrength::Standard), mode);
            let (in_st, std_st, bias_st, _) = run_six_noisy_frames(bank.preset(DenoiseStrength::Strong), mode);

            assert!(bias_l.abs() < 1e-3 && bias_s.abs() < 1e-3 && bias_st.abs() < 1e-3);
            assert!(std_l < in_l * 0.60, "{mode:?}: light std {std_l} vs {in_l}");
            assert!(
                std_st < std_s && std_s < std_l,
                "{mode:?}: expected monotonic noise drop strong={std_st} < standard={std_s} < light={std_l} (inputs {in_st}/{in_s}/{in_l})"
            );
        }

        let (in_cl, std_cl, bias_cl, out_cl) = run_six_noisy_frames(
            bank.preset(DenoiseStrength::Light),
            FusedSpatialMode::ChromaOnlyHalfRes3x3,
        );
        let (_, std_cs, bias_cs, out_cs) = run_six_noisy_frames(
            bank.preset(DenoiseStrength::Standard),
            FusedSpatialMode::ChromaOnlyHalfRes3x3,
        );
        let (_, std_cst, bias_cst, out_cst) = run_six_noisy_frames(
            bank.preset(DenoiseStrength::Strong),
            FusedSpatialMode::ChromaOnlyHalfRes3x3,
        );
        assert!(bias_cl.abs() < 1e-3 && bias_cs.abs() < 1e-3 && bias_cst.abs() < 1e-3);
        assert!(std_cl < in_cl * 0.60 && std_cs < in_cl * 0.60 && std_cst < in_cl * 0.60);
        let cstd_l = cell_chroma_std(&out_cl, 32, 32);
        let cstd_s = cell_chroma_std(&out_cs, 32, 32);
        let cstd_st = cell_chroma_std(&out_cst, 32, 32);
        assert!(
            cstd_st < cstd_s && cstd_s < cstd_l,
            "ChromaOnlyHalfRes3x3 chroma noise monotonic: strong={cstd_st} < standard={cstd_s} < light={cstd_l}"
        );
        assert_ne!(out_cl, out_cs);
        assert_ne!(out_cs, out_cst);
    }

    #[test]
    fn uniform_bank_returns_same_preset_for_all_strengths() {
        let preset = DenoisePreset::from_json(REPO_STANDARD_JSON).expect("стандартный пресет валиден");
        let bank = DenoisePresetBank::uniform(preset.clone());
        for strength in DenoiseStrength::ALL {
            assert_eq!(bank.preset(strength), &preset);
        }
    }

    #[test]
    fn bank_rejects_malformed_json_and_incompatible_sampler_or_memory_form() {
        let bad_json = DenoisePresetBank::from_json("{bad", REPO_STANDARD_JSON, REPO_STANDARD_JSON);
        assert!(matches!(
            bad_json,
            Err(DenoisePresetBankError::Preset {
                strength: DenoiseStrength::Light,
                ..
            })
        ));

        let wrong_sampler = REPO_STANDARD_JSON.replace("\"catmull_rom\"", "\"nearest\"");
        let bad_sampler = DenoisePresetBank::from_json(REPO_STANDARD_JSON, REPO_STANDARD_JSON, &wrong_sampler);
        assert!(matches!(
            bad_sampler,
            Err(DenoisePresetBankError::IncompatibleSampler {
                strength: DenoiseStrength::Strong,
                found: HistorySampler::Nearest,
            })
        ));

        let wrong_form = REPO_STANDARD_JSON.replace("\"anchored\"", "\"frame_following\"");
        let bad_form = DenoisePresetBank::from_json(REPO_STANDARD_JSON, &wrong_form, REPO_STANDARD_JSON);
        assert!(matches!(
            bad_form,
            Err(DenoisePresetBankError::IncompatibleMemoryForm {
                strength: DenoiseStrength::Standard,
                found: MemoryForm::FrameFollowing,
            })
        ));
    }
}
