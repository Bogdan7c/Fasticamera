//! Стадия «Временной: проверка по модели шума» — кандидат 1 временного слоя (`denoise_model::candidates::noise_check`)
//! на стенде: описание, ручки и перевод ручек в параметры кандидата. GPU и учёт памяти — у общей обёртки
//! ([`super::TemporalLabStage`]).
//!
//! Диапазоны и умолчания ручек — те же, что у модели (`KnobRange` кандидата); тест модуля сверяет их число в число,
//! чтобы ползунок стенда не обещал того, что модель отвергнет. Литералы — десятичные `f64`: из `f32` модели они
//! расширились бы в «0.10000000149…» и введённое руками 0,1 оказалось бы ниже нижней границы.

use denoise_model::{FoldStrength, NoiseCheckParams, ShadowLevel, ShadowStrictness, Strictness, TemporalVariant};
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::{ACCUMULATION_LIMIT, ALIGNMENT, ALIGNMENT_TOLERANCE, MEMORY_FORM, SAMPLER, missing};
use super::{TEMPORAL_INPUTS, TemporalLabStage};
use crate::descriptor::{StageDescriptor, StageId};
use crate::knob::{KnobId, KnobScale, KnobSpec, KnobUnit, StageKnob};
use crate::registry::{StageCreateError, StageFactory};
use crate::stage::{LabStage, StageGpuSetup, StageKnobs};

/// Ручка «Сила».
pub const STRENGTH: KnobSpec = KnobSpec {
    id: KnobId("strength"),
    title: "Сила",
    hint: "Насколько доверять памяти прошлых кадров. 1 — полное накопление до предела, 0 — слой отдаёт текущий \
           кадр как есть (картинка без шумодава).",
    unit: KnobUnit::Fraction,
    min: 0.0,
    max: 1.0,
    default: 1.0,
    scale: KnobScale::Linear,
};

/// Ручка «Строгость».
pub const STRICTNESS: KnobSpec = KnobSpec {
    id: KnobId("strictness"),
    title: "Строгость: шум или движение",
    hint: "Какое отличие кадра от памяти ещё считать шумом, в сигмах модели шума этого ISO. МЕНЬШЕ — строже: \
           память чаще отбрасывается (меньше призраков, но больше остаточного шума). Вдвое больше порога — память \
           здесь не верна совсем.",
    unit: KnobUnit::NoiseSigmas,
    min: 0.5,
    max: 8.0,
    default: 2.0,
    scale: KnobScale::Logarithmic,
};

/// Ручка «Строгость в тенях».
pub const SHADOW_STRICTNESS: KnobSpec = KnobSpec {
    id: KnobId("shadow_strictness"),
    title: "Строгость в тенях",
    hint: "Множитель строгости у самого чёрного (к уровню «где кончаются тени» плавно переходит в 1). Меньше 1 — \
           строже в тенях (против пятнистой очистки), больше 1 — мягче (тени чище, риск следов). 1 — тени как всё.",
    unit: KnobUnit::Multiplier,
    min: 0.25,
    max: 4.0,
    default: 1.0,
    scale: KnobScale::Logarithmic,
};

/// Ручка «Где кончаются тени».
pub const SHADOW_LEVEL: KnobSpec = KnobSpec {
    id: KnobId("shadow_level"),
    title: "Где кончаются тени",
    hint: "Яркость (доля белого сенсора), выше которой тени кончаются и строгость в тенях больше не действует. \
           0,02 — около 5,6 ступени ниже белого.",
    unit: KnobUnit::FractionOfWhite,
    min: 0.001,
    max: 0.25,
    default: 0.02,
    scale: KnobScale::Logarithmic,
};

/// Описание стадии.
pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("temporal_noise_check"),
    title: "Временной: проверка по модели шума",
    hint: "Складывает кадр с памятью прошлых кадров (перенесённой по движению камеры). Отличие кадра от памяти, \
           которое объяснимо шумом этого ISO, складывается; необъяснимое (движение, другой предмет) — память в этом \
           месте отбрасывается. Решает по ячейке 2×2 мозаики.",
    knobs: &[
        StageKnob::Choice(MEMORY_FORM),
        StageKnob::Number(STRENGTH),
        StageKnob::Number(STRICTNESS),
        StageKnob::Number(SHADOW_STRICTNESS),
        StageKnob::Number(SHADOW_LEVEL),
        StageKnob::Number(ACCUMULATION_LIMIT),
        StageKnob::Choice(SAMPLER),
        StageKnob::Choice(ALIGNMENT),
        StageKnob::Number(ALIGNMENT_TOLERANCE),
    ],
    inputs: TEMPORAL_INPUTS,
    // Кандидат 1 читает и пишет только свою ячейку 2×2 (`TemporalDenoiser::access`).
    access: MosaicStageAccess::InPlace,
};

/// Строка реестра.
pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create,
};

fn create(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    TemporalLabStage::new(setup, &STAGE, variant_from_knobs).map(|stage| Box::new(stage) as Box<dyn LabStage>)
}

/// Ручки стадии → вариант «проверка по модели шума». Ошибка — словами, с именем ручки.
pub fn variant_from_knobs(knobs: &StageKnobs) -> Result<TemporalVariant, String> {
    // f64 → f32: ручки — множители порядка единиц, точность f32 с запасом; диапазоны сверены тестом.
    let number = |spec: &KnobSpec| -> Result<f32, String> {
        knobs
            .value(spec.id)
            .map(|value| value.get() as f32)
            .ok_or_else(|| missing(spec.id))
    };
    let named = |spec: &KnobSpec, error: denoise_model::InvalidNoiseCheckKnob| format!("ручка `{}`: {error}", spec.id);
    Ok(TemporalVariant::NoiseModelCheck(NoiseCheckParams {
        strength: FoldStrength::new(number(&STRENGTH)?).map_err(|error| named(&STRENGTH, error))?,
        strictness: Strictness::new(number(&STRICTNESS)?).map_err(|error| named(&STRICTNESS, error))?,
        shadow_strictness: ShadowStrictness::new(number(&SHADOW_STRICTNESS)?)
            .map_err(|error| named(&SHADOW_STRICTNESS, error))?,
        shadow_level: ShadowLevel::new(number(&SHADOW_LEVEL)?).map_err(|error| named(&SHADOW_LEVEL, error))?,
    }))
}

#[cfg(test)]
mod tests {
    use denoise_model::KnobRange;

    use super::*;
    use crate::stages::temporal::tests_support::assert_spec_matches_model;

    #[test]
    fn knob_ranges_equal_the_model_ranges_and_their_edges_pass_the_model() {
        let pairs: [(&KnobSpec, KnobRange); 4] = [
            (&STRENGTH, FoldStrength::RANGE),
            (&STRICTNESS, Strictness::RANGE),
            (&SHADOW_STRICTNESS, ShadowStrictness::RANGE),
            (&SHADOW_LEVEL, ShadowLevel::RANGE),
        ];
        for (spec, range) in pairs {
            assert_spec_matches_model(spec, range);
        }
    }

    #[test]
    fn every_knob_reaches_its_own_parameter() {
        let mut knobs = StageKnobs::defaults(&STAGE);
        let TemporalVariant::NoiseModelCheck(defaults) = variant_from_knobs(&knobs).unwrap() else {
            panic!("не тот вариант");
        };
        assert_eq!(defaults, NoiseCheckParams::default());
        // Каждая ручка меняет ровно свой параметр (а не соседний): ставим по одной.
        let settings = |knobs: &mut StageKnobs, spec: &KnobSpec, value: f64| {
            knobs.set(spec.id, crate::knob::StageKnobValue::Number(spec.check(value).unwrap()));
        };
        settings(&mut knobs, &STRENGTH, 0.25);
        settings(&mut knobs, &STRICTNESS, 3.5);
        settings(&mut knobs, &SHADOW_STRICTNESS, 0.5);
        settings(&mut knobs, &SHADOW_LEVEL, 0.1);
        let TemporalVariant::NoiseModelCheck(params) = variant_from_knobs(&knobs).unwrap() else {
            panic!("не тот вариант");
        };
        assert_eq!(params.strength.value(), 0.25);
        assert_eq!(params.strictness.sigmas(), 3.5);
        assert_eq!(params.shadow_strictness.multiplier(), 0.5);
        assert_eq!(params.shadow_level.fraction_of_white(), 0.1);
    }
}
