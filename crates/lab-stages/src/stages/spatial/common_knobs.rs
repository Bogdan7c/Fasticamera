//! Общие ручки пространственного слоя (едины у `Wavelet`, `LumaChroma` и `Bilateral`).

use denoise_model::spatial::{
    ChromaStrength, DetailPreserve, FreshBoost, LumaStrength, ShadowBoost, SpatialParams, SpatialShadowLevel,
};

use crate::knob::{KnobId, KnobScale, KnobSpec, KnobUnit, StageKnob};
use crate::stage::StageKnobs;

pub const LUMA_STRENGTH: KnobSpec = KnobSpec {
    id: KnobId("luma_strength"),
    title: "Сила яркости",
    hint: "Сколько яркостного шума убирать относительно 1 сигмы модели. 0 - яркость не трогается бит-в-бит.",
    unit: KnobUnit::Multiplier,
    min: 0.0,
    max: 4.0,
    default: 1.0,
    scale: KnobScale::Linear,
};

pub const CHROMA_STRENGTH: KnobSpec = KnobSpec {
    id: KnobId("chroma_strength"),
    title: "Сила цветного шума",
    hint: "Насколько сильнее чистить цветную сыпь (Cr, Cb). 0 - цвет не трогается.",
    unit: KnobUnit::Multiplier,
    min: 0.0,
    max: 8.0,
    default: 2.5,
    scale: KnobScale::Linear,
};

pub const SHADOW_BOOST: KnobSpec = KnobSpec {
    id: KnobId("shadow_boost"),
    title: "Усиление в тенях",
    hint: "Множитель чистки у чёрного (к уровню теней плавно сходит к 1). Больше 1 - тени и полосатость чище.",
    unit: KnobUnit::Multiplier,
    min: 0.25,
    max: 4.0,
    default: 1.5,
    scale: KnobScale::Logarithmic,
};

pub const SHADOW_LEVEL: KnobSpec = KnobSpec {
    id: KnobId("shadow_level"),
    title: "Уровень теней",
    hint: "Доля белого сенсора, выше которой теневое усиление сходит на 1 (0,03 - около 5 ступеней ниже белого).",
    unit: KnobUnit::FractionOfWhite,
    min: 0.001,
    max: 0.25,
    default: 0.03,
    scale: KnobScale::Logarithmic,
};

pub const DETAIL_PRESERVE: KnobSpec = KnobSpec {
    id: KnobId("detail_preserve"),
    title: "Сохранение деталей",
    hint: "Больше - строже краестоп и меньше размытия мелкой фактуры; меньше - сильнее сглаживание.",
    unit: KnobUnit::Multiplier,
    min: 0.25,
    max: 4.0,
    default: 1.0,
    scale: KnobScale::Logarithmic,
};

pub const FRESH_BOOST: KnobSpec = KnobSpec {
    id: KnobId("fresh_boost"),
    title: "Усиление на свежих местах",
    hint: "Надбавка силы там, где временной слой не накопил кадров (count = 1). На накопленных местах сходит к 1.",
    unit: KnobUnit::Multiplier,
    min: 0.5,
    max: 4.0,
    default: 1.5,
    scale: KnobScale::Logarithmic,
};

pub const SPATIAL_KNOBS: &[StageKnob] = &[
    StageKnob::Number(LUMA_STRENGTH),
    StageKnob::Number(CHROMA_STRENGTH),
    StageKnob::Number(SHADOW_BOOST),
    StageKnob::Number(SHADOW_LEVEL),
    StageKnob::Number(DETAIL_PRESERVE),
    StageKnob::Number(FRESH_BOOST),
];

/// Переводит общие пространственные ручки в [`SpatialParams`] с указанной ручкой уровня теней.
pub fn spatial_params_from_knobs_with_shadow_level(
    knobs: &StageKnobs,
    shadow_level_spec: KnobSpec,
) -> Result<SpatialParams, String> {
    let get = |spec: KnobSpec| {
        knobs
            .value(spec.id)
            .ok_or_else(|| format!("нет ручки `{}`", spec.id))
            .map(|v| v.get() as f32)
    };
    Ok(SpatialParams {
        luma_strength: LumaStrength::new(get(LUMA_STRENGTH)?).map_err(|e| e.to_string())?,
        chroma_strength: ChromaStrength::new(get(CHROMA_STRENGTH)?).map_err(|e| e.to_string())?,
        shadow_boost: ShadowBoost::new(get(SHADOW_BOOST)?).map_err(|e| e.to_string())?,
        shadow_level: SpatialShadowLevel::new(get(shadow_level_spec)?).map_err(|e| e.to_string())?,
        detail_preserve: DetailPreserve::new(get(DETAIL_PRESERVE)?).map_err(|e| e.to_string())?,
        fresh_boost: FreshBoost::new(get(FRESH_BOOST)?).map_err(|e| e.to_string())?,
    })
}

pub fn spatial_params_from_knobs(knobs: &StageKnobs) -> Result<SpatialParams, String> {
    spatial_params_from_knobs_with_shadow_level(knobs, SHADOW_LEVEL)
}
