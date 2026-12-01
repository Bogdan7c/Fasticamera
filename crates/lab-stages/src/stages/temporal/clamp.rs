//! Стадия «Временной: зажим к окрестности» — кандидат 2 временного слоя
//! (`denoise_model::candidates::neighbourhood_clamp`) на стенде: описание, ручки и перевод ручек в параметры кандидата.
//! GPU и учёт памяти — у общей обёртки ([`super::TemporalLabStage`]).
//!
//! Диапазоны и умолчания — те же, что у модели (`KnobRange`), литералы десятичные (см. `noise_check`).

use denoise_model::{
    BoxWidth, ClampParams, ClampShadowLevel, ClampStrength, CountDropThreshold, ShadowBoxWidth, TemporalVariant,
};
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::{ACCUMULATION_LIMIT, ALIGNMENT, ALIGNMENT_TOLERANCE, SAMPLER, missing};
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

/// Ручка «Ширина коробки».
pub const BOX_WIDTH: KnobSpec = KnobSpec {
    id: KnobId("box_width"),
    title: "Ширина коробки",
    hint: "Насколько память может отличаться от соседей текущего кадра, в сигмах их разброса (не меньше шума этого \
           ISO). УЖЕ — строже: меньше следов за движущимся, но фактура мягче и шума остаётся больше.",
    unit: KnobUnit::NoiseSigmas,
    min: 0.5,
    max: 4.0,
    default: 1.25,
    scale: KnobScale::Logarithmic,
};

/// Ручка «Порог сброса счёта».
pub const COUNT_DROP: KnobSpec = KnobSpec {
    id: KnobId("count_drop"),
    title: "Порог сброса счёта",
    hint: "Если коробка сдвинула память больше чем на столько сигм, память здесь забывается (счёт кадров падает до \
           одного; вдвое больше порога — забыта совсем). МЕНЬШЕ — вылетевшую из коробки память забывают быстрее: \
           меньше «тяги» к старому на открывшемся фоне.",
    unit: KnobUnit::NoiseSigmas,
    min: 0.1,
    max: 4.0,
    default: 1.0,
    scale: KnobScale::Logarithmic,
};

/// Ручка «Коробка в тенях».
pub const SHADOW_BOX_WIDTH: KnobSpec = KnobSpec {
    id: KnobId("shadow_box_width"),
    title: "Коробка в тенях",
    hint: "Множитель ширины коробки у самого чёрного (к уровню «где кончаются тени» плавно переходит в 1). Меньше 1 \
           — строже в тенях (против пятнистой очистки), больше 1 — мягче (тени чище, риск следов).",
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
    hint: "Яркость (доля белого сенсора), выше которой тени кончаются и множитель коробки в тенях больше не действует. \
           0,02 — около 5,6 ступени ниже белого.",
    unit: KnobUnit::FractionOfWhite,
    min: 0.001,
    max: 0.25,
    default: 0.02,
    scale: KnobScale::Logarithmic,
};

/// Описание стадии.
pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("temporal_clamp"),
    title: "Временной: зажим к окрестности",
    hint: "Складывает кадр с памятью прошлых кадров (перенесённой по движению камеры), но сначала зажимает память в \
           разброс соседей того же цвета в текущем кадре: память, которой «здесь не может быть», обрезается и \
           забывается. Подход TAA; известная слабость — узкий след у края движущегося предмета.",
    knobs: &[
        StageKnob::Number(STRENGTH),
        StageKnob::Number(BOX_WIDTH),
        StageKnob::Number(COUNT_DROP),
        StageKnob::Number(SHADOW_BOX_WIDTH),
        StageKnob::Number(SHADOW_LEVEL),
        StageKnob::Number(ACCUMULATION_LIMIT),
        StageKnob::Choice(SAMPLER),
        StageKnob::Choice(ALIGNMENT),
        StageKnob::Number(ALIGNMENT_TOLERANCE),
    ],
    inputs: TEMPORAL_INPUTS,
    // Кандидат 2 читает соседей текущего кадра (`TemporalDenoiser::access`): выход пишется целиком.
    access: MosaicStageAccess::ReadNeighbours,
};

/// Строка реестра.
pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create,
};

fn create(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    TemporalLabStage::new(setup, &STAGE, variant_from_knobs).map(|stage| Box::new(stage) as Box<dyn LabStage>)
}

/// Ручки стадии → вариант «зажим к окрестности». Ошибка — словами, с именем ручки.
pub fn variant_from_knobs(knobs: &StageKnobs) -> Result<TemporalVariant, String> {
    // f64 → f32: ручки — множители порядка единиц, точность f32 с запасом; диапазоны сверены тестом.
    let number = |spec: &KnobSpec| -> Result<f32, String> {
        knobs
            .value(spec.id)
            .map(|value| value.get() as f32)
            .ok_or_else(|| missing(spec.id))
    };
    let named = |spec: &KnobSpec, error: denoise_model::InvalidClampKnob| format!("ручка `{}`: {error}", spec.id);
    Ok(TemporalVariant::NeighbourhoodClamp(ClampParams {
        strength: ClampStrength::new(number(&STRENGTH)?).map_err(|error| named(&STRENGTH, error))?,
        box_width: BoxWidth::new(number(&BOX_WIDTH)?).map_err(|error| named(&BOX_WIDTH, error))?,
        count_drop: CountDropThreshold::new(number(&COUNT_DROP)?).map_err(|error| named(&COUNT_DROP, error))?,
        shadow_box_width: ShadowBoxWidth::new(number(&SHADOW_BOX_WIDTH)?)
            .map_err(|error| named(&SHADOW_BOX_WIDTH, error))?,
        shadow_level: ClampShadowLevel::new(number(&SHADOW_LEVEL)?).map_err(|error| named(&SHADOW_LEVEL, error))?,
    }))
}

#[cfg(test)]
mod tests {
    use denoise_model::KnobRange;

    use super::*;
    use crate::knob::StageKnobValue;
    use crate::stages::temporal::tests_support::assert_spec_matches_model;

    #[test]
    fn knob_ranges_equal_the_model_ranges_and_their_edges_pass_the_model() {
        let pairs: [(&KnobSpec, KnobRange); 5] = [
            (&STRENGTH, ClampStrength::RANGE),
            (&BOX_WIDTH, BoxWidth::RANGE),
            (&COUNT_DROP, CountDropThreshold::RANGE),
            (&SHADOW_BOX_WIDTH, ShadowBoxWidth::RANGE),
            (&SHADOW_LEVEL, ClampShadowLevel::RANGE),
        ];
        for (spec, range) in pairs {
            assert_spec_matches_model(spec, range);
        }
    }

    #[test]
    fn every_knob_reaches_its_own_parameter() {
        let mut knobs = StageKnobs::defaults(&STAGE);
        let TemporalVariant::NeighbourhoodClamp(defaults) = variant_from_knobs(&knobs).unwrap() else {
            panic!("не тот вариант");
        };
        assert_eq!(defaults, ClampParams::default());
        let mut put = |spec: &KnobSpec, value: f64| {
            knobs.set(spec.id, StageKnobValue::Number(spec.check(value).unwrap()));
        };
        put(&STRENGTH, 0.5);
        put(&BOX_WIDTH, 2.5);
        put(&COUNT_DROP, 0.25);
        put(&SHADOW_BOX_WIDTH, 2.0);
        put(&SHADOW_LEVEL, 0.005);
        let TemporalVariant::NeighbourhoodClamp(params) = variant_from_knobs(&knobs).unwrap() else {
            panic!("не тот вариант");
        };
        assert_eq!(params.strength.value(), 0.5);
        assert_eq!(params.box_width.sigmas(), 2.5);
        assert_eq!(params.count_drop.sigmas(), 0.25);
        assert_eq!(params.shadow_box_width.multiplier(), 2.0);
        assert_eq!(params.shadow_level.fraction_of_white(), 0.005);
    }
}
