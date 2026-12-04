//! Загрузка JSON-пресета шумодава в единой схеме стенда и продукта (`fasticamera-lab-settings` v1, DN15).
//!
//! Читает как раздельные стадии (`hot_pixels`, `temporal_noise_check`, `spatial_bilateral` /
//! `spatial_chroma_half`), так и единую стадию `fused_denoise`, строго отвергая неизвестные поля,
//! стадии, ручки и значения вне допустимых диапазонов модели.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;

use crate::SaturationLevel;
use crate::candidates::{FoldStrength, NoiseCheckParams, ShadowLevel, ShadowStrictness, Strictness};
use crate::fused_reference::FusedSpatialMode;
use crate::hot_pixels::{ColdSigma, HotPixelParams, HotSigma, PointProtectSigma};
use crate::memory_form::MemoryForm;
use crate::params::{AccumulationLimit, AlignmentTolerance, AlignmentUse, HistorySampler, TemporalParams};
use crate::spatial::{
    ChromaStrength, DetailPreserve, FreshBoost, LumaStrength, ShadowBoost, SpatialParams, SpatialShadowLevel,
};

/// Имя формата файла настроек стенда и пресета шумодава.
pub const PRESET_FORMAT: &str = "fasticamera-lab-settings";
/// Поддерживаемая версия формата.
pub const PRESET_VERSION: u32 = 1;

/// Политика совмещения кадров в пресете.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresetAlignment {
    /// Неподвижная камера (штатив).
    Tripod,
    /// Только гироскоп.
    Gyro,
    /// Гироскоп + уточнение по картинке.
    #[default]
    GyroAndImage,
}

impl PresetAlignment {
    pub const fn policy(self) -> AlignmentUse {
        match self {
            Self::Tripod => AlignmentUse::AssumeStatic,
            Self::Gyro | Self::GyroAndImage => AlignmentUse::MotionModule,
        }
    }
}

/// Валидированный пресет цепочки `HotPixels -> Anchored CR5 -> Spatial`.
#[derive(Debug, Clone, PartialEq)]
pub struct DenoisePreset {
    pub hot_pixels_enabled: bool,
    pub hot_pixels: HotPixelParams,
    pub temporal_enabled: bool,
    pub memory_form: MemoryForm,
    pub temporal_knobs: NoiseCheckParams,
    pub temporal_params: TemporalParams,
    pub alignment: PresetAlignment,
    pub spatial_mode: FusedSpatialMode,
    pub spatial_params: SpatialParams,
}

impl Default for DenoisePreset {
    fn default() -> Self {
        Self {
            hot_pixels_enabled: true,
            hot_pixels: HotPixelParams::default(),
            temporal_enabled: true,
            memory_form: MemoryForm::Anchored,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params: TemporalParams {
                limit: AccumulationLimit::DEFAULT,
                sampler: HistorySampler::CatmullRom,
                saturation: SaturationLevel::DEFAULT,
                alignment_tolerance: AlignmentTolerance::DEFAULT,
            },
            alignment: PresetAlignment::GyroAndImage,
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            spatial_params: SpatialParams::default(),
        }
    }
}

/// Ошибка чтения или валидации JSON-пресета.
#[derive(Debug, thiserror::Error)]
pub enum DenoisePresetError {
    #[error("пресет шумодава: {0}")]
    Json(#[from] serde_json::Error),
    #[error("пресет шумодава: формат `{found}`, ожидался `{PRESET_FORMAT}`")]
    WrongFormat { found: String },
    #[error("пресет шумодава: версия {found}, поддерживается {PRESET_VERSION}")]
    UnsupportedVersion { found: u32 },
    #[error("пресет шумодава: неизвестная стадия `{stage}`")]
    UnknownStage { stage: String },
    #[error("пресет шумодава: стадия `{stage}` встречается дважды")]
    DuplicateStage { stage: String },
    #[error("пресет шумодава: у стадии `{stage}` нет ручки `{knob}`")]
    UnknownKnob { stage: String, knob: String },
    #[error("пресет шумодава: ручка `{stage}.{knob}`: {reason}")]
    BadKnobValue {
        stage: String,
        knob: String,
        reason: String,
    },
    #[error("пресет шумодава: одновременно включены несовместимые пространственные стадии")]
    ConflictingStages,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetFile {
    format: String,
    version: u32,
    stages: Vec<PresetStageFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetStageFile {
    stage: String,
    enabled: bool,
    knobs: BTreeMap<String, PresetKnobValue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum PresetKnobValue {
    Number(f64),
    Choice(String),
}

impl PresetKnobValue {
    fn as_f32(&self, stage: &str, knob: &str) -> Result<f32, DenoisePresetError> {
        match self {
            Self::Number(value) if value.is_finite() => Ok(*value as f32),
            Self::Number(value) => Err(bad_knob(stage, knob, format!("неконечное число {value}"))),
            Self::Choice(choice) => Err(bad_knob(
                stage,
                knob,
                format!("ожидалось число, получена строка `{choice}`"),
            )),
        }
    }

    fn as_f64(&self, stage: &str, knob: &str) -> Result<f64, DenoisePresetError> {
        match self {
            Self::Number(value) if value.is_finite() => Ok(*value),
            Self::Number(value) => Err(bad_knob(stage, knob, format!("неконечное число {value}"))),
            Self::Choice(choice) => Err(bad_knob(
                stage,
                knob,
                format!("ожидалось число, получена строка `{choice}`"),
            )),
        }
    }

    fn as_choice<'a>(&'a self, stage: &str, knob: &str) -> Result<&'a str, DenoisePresetError> {
        match self {
            Self::Choice(choice) => Ok(choice.as_str()),
            Self::Number(value) => Err(bad_knob(
                stage,
                knob,
                format!("ожидалась строка выбора, получено число {value}"),
            )),
        }
    }
}

fn bad_knob(stage: &str, knob: &str, reason: impl Into<String>) -> DenoisePresetError {
    DenoisePresetError::BadKnobValue {
        stage: stage.to_owned(),
        knob: knob.to_owned(),
        reason: reason.into(),
    }
}

impl DenoisePreset {
    /// Разобрать и провалидировать JSON в схеме `fasticamera-lab-settings` v1.
    pub fn from_json(json: &str) -> Result<Self, DenoisePresetError> {
        let parsed: PresetFile = serde_json::from_str(json)?;
        if parsed.format != PRESET_FORMAT {
            return Err(DenoisePresetError::WrongFormat { found: parsed.format });
        }
        if parsed.version != PRESET_VERSION {
            return Err(DenoisePresetError::UnsupportedVersion { found: parsed.version });
        }

        let mut seen = HashSet::new();
        let mut preset = Self::default();
        let mut saw_separate_hot = false;
        let mut saw_separate_temporal = false;
        let mut enabled_separate_spatial: Vec<FusedSpatialMode> = Vec::new();
        let mut saw_fused = false;

        for entry in &parsed.stages {
            if !seen.insert(entry.stage.clone()) {
                return Err(DenoisePresetError::DuplicateStage {
                    stage: entry.stage.clone(),
                });
            }
            match entry.stage.as_str() {
                "hot_pixels" => {
                    saw_separate_hot = true;
                    preset.hot_pixels_enabled = entry.enabled;
                    apply_hot_knobs(&entry.stage, &entry.knobs, &mut preset.hot_pixels)?;
                }
                "temporal_noise_check" => {
                    saw_separate_temporal = true;
                    preset.temporal_enabled = entry.enabled;
                    apply_temporal_knobs(
                        &entry.stage,
                        &entry.knobs,
                        &mut preset.memory_form,
                        &mut preset.temporal_knobs,
                        &mut preset.temporal_params,
                        &mut preset.alignment,
                    )?;
                }
                "spatial_bilateral" => {
                    if entry.enabled {
                        enabled_separate_spatial.push(FusedSpatialMode::Bilateral5x5);
                    }
                    apply_spatial_knobs(&entry.stage, &entry.knobs, false, &mut preset.spatial_params)?;
                }
                "spatial_chroma_half" => {
                    if entry.enabled {
                        enabled_separate_spatial.push(FusedSpatialMode::ChromaOnlyHalfRes);
                    }
                    apply_spatial_knobs(&entry.stage, &entry.knobs, false, &mut preset.spatial_params)?;
                }
                "fused_denoise" => {
                    saw_fused = true;
                    apply_fused_knobs(&entry.stage, &entry.knobs, &mut preset)?;
                    if !entry.enabled {
                        preset.hot_pixels_enabled = false;
                        preset.temporal_enabled = false;
                        preset.spatial_mode = FusedSpatialMode::Off;
                    }
                }
                _ => {
                    return Err(DenoisePresetError::UnknownStage {
                        stage: entry.stage.clone(),
                    });
                }
            }
        }

        if saw_fused && (saw_separate_hot || saw_separate_temporal || !enabled_separate_spatial.is_empty()) {
            return Err(DenoisePresetError::ConflictingStages);
        }
        if enabled_separate_spatial.len() > 1 {
            return Err(DenoisePresetError::ConflictingStages);
        }
        if !saw_fused && let Some(&mode) = enabled_separate_spatial.first() {
            preset.spatial_mode = mode;
        }
        Ok(preset)
    }
}

fn apply_hot_knobs(
    stage: &str,
    knobs: &BTreeMap<String, PresetKnobValue>,
    out: &mut HotPixelParams,
) -> Result<(), DenoisePresetError> {
    for (name, val) in knobs {
        match name.as_str() {
            "hot_sigma" => {
                out.hot_sigma =
                    HotSigma::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            "cold_sigma" => {
                out.cold_sigma =
                    ColdSigma::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            "point_protect_sigma" => {
                out.point_protect_sigma = PointProtectSigma::new(val.as_f32(stage, name)?)
                    .map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            _ => {
                return Err(DenoisePresetError::UnknownKnob {
                    stage: stage.to_owned(),
                    knob: name.clone(),
                });
            }
        }
    }
    Ok(())
}

fn apply_temporal_knobs(
    stage: &str,
    knobs: &BTreeMap<String, PresetKnobValue>,
    memory_form: &mut MemoryForm,
    out_knobs: &mut NoiseCheckParams,
    out_params: &mut TemporalParams,
    alignment: &mut PresetAlignment,
) -> Result<(), DenoisePresetError> {
    for (name, val) in knobs {
        if !try_apply_temporal_knob(stage, name, val, out_knobs, out_params, alignment)? {
            match name.as_str() {
                "memory_form" => {
                    *memory_form = match val.as_choice(stage, name)? {
                        "anchored" => MemoryForm::Anchored,
                        "frame_following" => MemoryForm::FrameFollowing,
                        other => return Err(bad_knob(stage, name, format!("неизвестная форма памяти `{other}`"))),
                    };
                }
                _ => {
                    return Err(DenoisePresetError::UnknownKnob {
                        stage: stage.to_owned(),
                        knob: name.clone(),
                    });
                }
            }
        }
    }
    Ok(())
}

fn try_apply_temporal_knob(
    stage: &str,
    name: &str,
    val: &PresetKnobValue,
    out_knobs: &mut NoiseCheckParams,
    out_params: &mut TemporalParams,
    alignment: &mut PresetAlignment,
) -> Result<bool, DenoisePresetError> {
    match name {
        "strength" => {
            out_knobs.strength =
                FoldStrength::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "strictness" => {
            out_knobs.strictness =
                Strictness::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "shadow_strictness" => {
            out_knobs.shadow_strictness =
                ShadowStrictness::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "shadow_level" => {
            out_knobs.shadow_level =
                ShadowLevel::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "accumulation_limit" => {
            let frames = val.as_f32(stage, name)?;
            if !(1.0..=64.0).contains(&frames) {
                return Err(bad_knob(stage, name, format!("предел {frames} вне 1..=64")));
            }
            out_params.limit = AccumulationLimit::new(frames).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "sampler" => {
            out_params.sampler = match val.as_choice(stage, name)? {
                "nearest" => HistorySampler::Nearest,
                "bilinear" => HistorySampler::Bilinear,
                "catmull_rom" => HistorySampler::CatmullRom,
                other => return Err(bad_knob(stage, name, format!("неизвестная выборка `{other}`"))),
            };
        }
        "alignment" => {
            *alignment = match val.as_choice(stage, name)? {
                "tripod" => PresetAlignment::Tripod,
                "gyro" => PresetAlignment::Gyro,
                "gyro_and_image" => PresetAlignment::GyroAndImage,
                other => return Err(bad_knob(stage, name, format!("неизвестное совмещение `{other}`"))),
            };
        }
        "alignment_tolerance" => {
            out_params.alignment_tolerance =
                AlignmentTolerance::new(val.as_f64(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn apply_spatial_knobs(
    stage: &str,
    knobs: &BTreeMap<String, PresetKnobValue>,
    allow_fused_shadow_alias: bool,
    out: &mut SpatialParams,
) -> Result<(), DenoisePresetError> {
    let shadow_key = if allow_fused_shadow_alias {
        "spatial_shadow_level"
    } else {
        "shadow_level"
    };
    for (name, val) in knobs {
        if name == shadow_key {
            out.shadow_level =
                SpatialShadowLevel::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
            continue;
        }
        if !try_apply_common_spatial_knob(stage, name, val, out)? {
            return Err(DenoisePresetError::UnknownKnob {
                stage: stage.to_owned(),
                knob: name.clone(),
            });
        }
    }
    Ok(())
}

fn try_apply_common_spatial_knob(
    stage: &str,
    name: &str,
    val: &PresetKnobValue,
    out: &mut SpatialParams,
) -> Result<bool, DenoisePresetError> {
    match name {
        "luma_strength" => {
            out.luma_strength =
                LumaStrength::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "chroma_strength" => {
            out.chroma_strength =
                ChromaStrength::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "shadow_boost" => {
            out.shadow_boost =
                ShadowBoost::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "detail_preserve" => {
            out.detail_preserve =
                DetailPreserve::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        "fresh_boost" => {
            out.fresh_boost =
                FreshBoost::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn apply_fused_knobs(
    stage: &str,
    knobs: &BTreeMap<String, PresetKnobValue>,
    out: &mut DenoisePreset,
) -> Result<(), DenoisePresetError> {
    for (name, val) in knobs {
        match name.as_str() {
            "hot_enabled" => {
                out.hot_pixels_enabled = match val.as_choice(stage, name)? {
                    "enabled" => true,
                    "disabled" => false,
                    other => return Err(bad_knob(stage, name, format!("неизвестный выбор `{other}`"))),
                };
            }
            "hot_sigma" => {
                out.hot_pixels.hot_sigma =
                    HotSigma::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            "cold_sigma" => {
                out.hot_pixels.cold_sigma =
                    ColdSigma::new(val.as_f32(stage, name)?).map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            "point_protect_sigma" => {
                out.hot_pixels.point_protect_sigma = PointProtectSigma::new(val.as_f32(stage, name)?)
                    .map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            "spatial_mode" => {
                out.spatial_mode = match val.as_choice(stage, name)? {
                    "off" => FusedSpatialMode::Off,
                    "bilateral" => FusedSpatialMode::Bilateral5x5,
                    "chroma_half" => FusedSpatialMode::ChromaOnlyHalfRes,
                    "bilateral_3x3" => FusedSpatialMode::Bilateral3x3,
                    "chroma_half_3x3" => FusedSpatialMode::ChromaOnlyHalfRes3x3,
                    other => return Err(bad_knob(stage, name, format!("неизвестный режим `{other}`"))),
                };
            }
            "spatial_shadow_level" => {
                out.spatial_params.shadow_level = SpatialShadowLevel::new(val.as_f32(stage, name)?)
                    .map_err(|e| bad_knob(stage, name, e.to_string()))?;
            }
            _ => {
                let handled = try_apply_temporal_knob(
                    stage,
                    name,
                    val,
                    &mut out.temporal_knobs,
                    &mut out.temporal_params,
                    &mut out.alignment,
                )? || try_apply_common_spatial_knob(stage, name, val, &mut out.spatial_params)?;
                if !handled {
                    return Err(DenoisePresetError::UnknownKnob {
                        stage: stage.to_owned(),
                        knob: name.clone(),
                    });
                }
            }
        }
    }
    Ok(())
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
    use crate::fused_reference::{FusedReferenceConfig, run_fused_reference_frame};
    use crate::ledger::{FrameFacts, MemoryLedger};
    use crate::noise_thresholds::NoiseThresholds;
    use crate::plane::{BayerLayout, ClipPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};

    const REPO_DEFAULT_PRESET: &str = include_str!("../../../device-profiles/denoise/06-bilateral-default.json");

    #[test]
    fn repo_default_preset_parses_and_matches_defaults() {
        let preset = DenoisePreset::from_json(REPO_DEFAULT_PRESET).expect("06-bilateral-default.json должен читаться");
        assert_eq!(preset, DenoisePreset::default());
        assert!(preset.hot_pixels_enabled);
        assert!(preset.temporal_enabled);
        assert_eq!(preset.memory_form, MemoryForm::Anchored);
        assert_eq!(preset.spatial_mode, FusedSpatialMode::Bilateral5x5);
    }

    #[test]
    fn rejects_unknown_fields_stages_knobs_and_out_of_range_values() {
        let unknown_root = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[],"extra":true}"#;
        assert!(matches!(
            DenoisePreset::from_json(unknown_root),
            Err(DenoisePresetError::Json(_))
        ));

        let wrong_version = r#"{"format":"fasticamera-lab-settings","version":2,"stages":[]}"#;
        assert!(matches!(
            DenoisePreset::from_json(wrong_version),
            Err(DenoisePresetError::UnsupportedVersion { found: 2 })
        ));

        let unknown_stage = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[{"stage":"mystery","enabled":true,"knobs":{}}]}"#;
        assert!(matches!(
            DenoisePreset::from_json(unknown_stage),
            Err(DenoisePresetError::UnknownStage { .. })
        ));

        let unknown_knob = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[{"stage":"spatial_bilateral","enabled":true,"knobs":{"bogus":1.0}}]}"#;
        assert!(matches!(
            DenoisePreset::from_json(unknown_knob),
            Err(DenoisePresetError::UnknownKnob { .. })
        ));

        let out_of_range = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"strictness":99.0}}]}"#;
        assert!(matches!(
            DenoisePreset::from_json(out_of_range),
            Err(DenoisePresetError::BadKnobValue { .. })
        ));
    }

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

    #[test]
    fn cpu_reference_with_default_preset_reduces_noise_and_preserves_below_black_mean() {
        let preset = DenoisePreset::from_json(REPO_DEFAULT_PRESET).unwrap();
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
        let mut rng = 0x5151_u64;
        let mut last_out = None;
        let mut input_std_sum = 0.0_f64;

        for seq in 1..=6u64 {
            // Линейный ноль с шумом (половина значений ниже нуля, SignedBelowBlack).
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
                    spatial_mode: preset.spatial_mode,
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
        let vals = out.values();
        let mean_out: f64 = vals.iter().map(|&v| f64::from(v)).sum::<f64>() / vals.len() as f64;
        let var_out: f64 = vals.iter().map(|&v| (f64::from(v) - mean_out).powi(2)).sum::<f64>() / vals.len() as f64;
        let std_in = input_std_sum / 6.0;
        let std_out = var_out.sqrt();
        assert!(
            (mean_out - mean_in).abs() < 1e-3,
            "bias too large: {mean_out} vs {mean_in}"
        );
        assert!(
            std_out < std_in * 0.45,
            "noise didn't drop enough: {std_in} -> {std_out}"
        );
    }
}
