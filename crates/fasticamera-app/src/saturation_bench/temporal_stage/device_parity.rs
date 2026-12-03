//! Паритет кандидата временного слоя на устройстве (см. `saturation_bench::stage_parity`): слой того же рецепта на
//! том же GPU гонит K кадров серии через `isp_vulkan::saturation::StageParityProbe`, эталон `denoise-model` сверяет
//! каждый кадр пошагово.
//!
//! # Пошагово, а не «K кадров эталона подряд»
//! Эталон кадра `k` берёт ВХОД кадра (бит в бит тот, что получил слой) и память GPU, прочитанную после кадра `k − 1`.
//! Так допуск — ошибка одного кадра (f32 шейдера против f64 эталона), как в `denoise-vulkan/tests/parity.rs`. Эталон,
//! идущий сам по себе K кадров, разошёлся бы с памятью `f16` на шаг хранения уже за пару кадров — это не дефект
//! компилятора, а разная точность хранения.
//!
//! # Память сверяется тоже (пакет J)
//! Раз эталон складывает с памятью GPU, ошибка ТОЛЬКО в записи памяти на устройстве в выход не попадает. Поэтому
//! после каждого кадра память GPU (значения, счёт кадров, метки насыщения) сверяется с памятью, которую записал
//! эталон этого кадра ([`super::memory_parity`]), и расхождения проваливают паритет так же, как выход.
//!
//! # Размер кадра паритета
//! Эталон CPU на кадре 4096×3072 — ≈ 1,5 с на кадр сложения на ПК (release, один поток), на телефоне ×2–3: 16 кадров
//! ≈ 50–75 с на строку, восемь строк — больше десяти минут на группу. Поэтому паритет идёт на своём кадре (сторона
//! кадра строки / [`crate::saturation_bench::gpu_executor`] `STAGE_PARITY_SIDE_DIVISOR`). Цена выбора: проверяются те же
//! шейдеры, те же восемь пайплайнов (`TemporalPipelines::new` не зависит от размера кадра) и та же формула на том же
//! драйвере, но не тот же экземпляр слоя, что мерил цену, и не тот же размер сетки групп.

use denoise_model::{
    BayerLayout, ClipPlane, CountPlane, FrameDecision, FrameFacts, FrameInput, GainPlane, MemoryForm, MemoryLedger,
    MosaicPlane, PlaneGeometry, PlaneOrigin, SaturationMap, SensorSaturation, TemporalMemory, TemporalParams,
    TemporalVariant,
};
use denoise_vulkan::layout::{CountSample, decode_counts, decode_values};
use denoise_vulkan::{HistoryPrecision, TemporalDenoiser, TemporalOutcome};
use isp_model::cfa::BayerPattern;
use isp_vulkan::plane_meaning::PlaneMeaningFacts;
use isp_vulkan::quality::MosaicStage;
use isp_vulkan::saturation::{
    BenchMosaicStage, STAGE_PROBE_FRAME_SLOTS, StageParityProbe, StageParityProbeConfig, StageProbeFrame,
};

use super::adapter::DenoiserBenchStage;
use super::facts::temporal_facts;
use super::memory_parity::{MemorySamples, MemoryTally, within_f32_tolerance};
use super::recipe::TemporalRecipe;
use crate::saturation_bench::bench_stage::BenchStageSetup;
use crate::saturation_bench::stage_parity::{
    ParityCoverage, StageParityOutcome, StageParityRecord, StageParityRequest,
};

/// Допуск словами (в подробностях строки): выход и память `f32` — [`within_f32_tolerance`], память `f16` и счёт —
/// шаг `f16`, метки — точно.
const OUTPUT_TOLERANCE_TEXT: &str = "2e-6 + 4e-6·|cpu|; f16: шаг";
/// Наименьшее нормальное `f16` (2⁻¹⁴): ниже — денормали с постоянным шагом хранения 2⁻²⁴.
const F16_MIN_NORMAL: f32 = 6.103_515_6e-5;

/// Эталон CPU: вариант и параметры, по которым он складывает. Обычно — те же, что у слоя ([`CpuReference::of`]);
/// другой эталон нужен только тесту «паритет не пустой» (с чужими ручками он обязан провалиться).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuReference {
    pub variant: TemporalVariant,
    pub params: TemporalParams,
}

impl CpuReference {
    /// Эталон рецепта (те же вариант и параметры, что получил слой).
    pub fn of(recipe: &TemporalRecipe) -> Result<Self, String> {
        Ok(Self {
            variant: recipe.variant(),
            params: recipe.params().map_err(|error| error.to_string())?,
        })
    }
}

/// Паритет рецепта `recipe` по запросу исполнителя (эталон — сам рецепт).
pub fn measure(recipe: &TemporalRecipe, request: &StageParityRequest<'_>) -> StageParityOutcome {
    match CpuReference::of(recipe) {
        Ok(reference) => measure_against(recipe, &reference, request),
        Err(reason) => StageParityOutcome::Unavailable { reason },
    }
}

/// Паритет слоя рецепта `recipe` против эталона `reference`.
pub fn measure_against(
    recipe: &TemporalRecipe,
    reference: &CpuReference,
    request: &StageParityRequest<'_>,
) -> StageParityOutcome {
    let outcome = match recipe.memory_form {
        MemoryForm::FrameFollowing => run(recipe, reference, request),
        MemoryForm::Anchored => super::anchored_parity::run(recipe, reference, request),
    };
    match outcome {
        Ok(record) => StageParityOutcome::Measured(record),
        Err(reason) => StageParityOutcome::Unavailable { reason },
    }
}

/// Счёт сверки по всем кадрам.
#[derive(Debug, Default)]
struct Tally {
    max_abs: f32,
    over_tolerance: u64,
    nan_samples: u64,
    first_violation: Option<String>,
}

impl Tally {
    /// Сверка выхода кадра `frame` (GPU против эталона) по отсчётам.
    fn compare(&mut self, frame: u64, gpu: &[f32], cpu: &[f32]) {
        for (index, (gpu_value, cpu_value)) in gpu.iter().zip(cpu).enumerate() {
            let violation = if !gpu_value.is_finite() || !cpu_value.is_finite() {
                self.nan_samples += 1;
                true
            } else {
                self.max_abs = self.max_abs.max((gpu_value - cpu_value).abs());
                let over = !within_f32_tolerance(*gpu_value, *cpu_value);
                self.over_tolerance += u64::from(over);
                over
            };
            if violation && self.first_violation.is_none() {
                self.first_violation = Some(format!(
                    "кадр {frame}, отсчёт {index}: GPU {gpu_value:e}, CPU {cpu_value:e}"
                ));
            }
        }
    }
}

/// Что эталону нужно знать о плоскости: геометрия, усиление и обрезка каждого отсчёта (как их видит шейдер).
pub(crate) struct ReferencePlane {
    pub(crate) geometry: PlaneGeometry,
    pub(crate) gains: GainPlane,
    pub(crate) clips: ClipPlane,
    /// Те же уровни обрезки по отсчётам (для учёта покрытия: какие отсчёты входа пересвечены).
    pub(crate) clip_levels: Vec<f32>,
}

impl ReferencePlane {
    pub(crate) fn new(meaning: &PlaneMeaningFacts) -> Result<Self, String> {
        let extent = meaning.extent();
        let layout = bayer_layout(meaning.pattern())?;
        let geometry = PlaneGeometry::new(
            camera_contract::geometry::PixelSize::new(extent.width, extent.height),
            PlaneOrigin { left: 0, top: 0 },
            layout,
        )
        .map_err(|error| error.to_string())?;
        let positions = || (0..extent.height).flat_map(move |y| (0..extent.width).map(move |x| (x, y)));
        let gains: Vec<f32> = positions().map(|(x, y)| meaning.sample_gain(x, y)).collect();
        let clips: Vec<f32> = positions().map(|(x, y)| meaning.clip_level(x, y)).collect();
        Ok(Self {
            geometry,
            gains: GainPlane::new(geometry, &gains).map_err(|error| error.to_string())?,
            clips: ClipPlane::new(geometry, &clips).map_err(|error| error.to_string())?,
            clip_levels: clips,
        })
    }
}

/// Раскладка мозаики эталона по раскладке смысла плоскости.
fn bayer_layout(pattern: BayerPattern) -> Result<BayerLayout, String> {
    [
        (BayerPattern::RGGB, BayerLayout::Rggb),
        (BayerPattern::GRBG, BayerLayout::Grbg),
        (BayerPattern::GBRG, BayerLayout::Gbrg),
        (BayerPattern::BGGR, BayerLayout::Bggr),
    ]
    .into_iter()
    .find(|(known, _)| *known == pattern)
    .map(|(_, layout)| layout)
    .ok_or_else(|| format!("раскладка мозаики {pattern:?} — не Bayer 2×2"))
}

/// Учёт трудных отсчётов входа кадра: пересвет (на уровне обрезки отсчёта и выше) и ноль.
pub(crate) fn count_input_coverage(coverage: &mut ParityCoverage, input: &[f32], clip_levels: &[f32]) {
    for (value, clip) in input.iter().zip(clip_levels) {
        coverage.input_clipped += u64::from(*value >= *clip);
        coverage.input_zero += u64::from(*value == 0.0);
    }
}

/// Учёт трудных отсчётов памяти после кадра: нули, денормали `f16`, насыщенные, накопленные и наибольший счёт.
fn count_memory_coverage(coverage: &mut ParityCoverage, values: &[f32], counts: &[CountSample]) {
    for value in values {
        coverage.memory_zero += u64::from(*value == 0.0);
        coverage.memory_f16_subnormal += u64::from(*value != 0.0 && value.abs() < F16_MIN_NORMAL);
    }
    for count in counts {
        coverage.memory_saturated += u64::from(count.saturation == SensorSaturation::Saturated);
        coverage.memory_accumulated += u64::from(count.frames > 1.0);
        // Счёт кадров дробный (сила сложения меньше 1, хранение в `f16`): для диагностики — до ближайшего целого.
        coverage.max_count = coverage.max_count.max(count.frames.round() as u32);
    }
}

/// Память слоя после последнего кадра, раскодированная на CPU (блокирующее чтение).
struct GpuMemory {
    precision: HistoryPrecision,
    values: Vec<f32>,
    counts: Vec<CountSample>,
}

impl GpuMemory {
    fn read(denoiser: &TemporalDenoiser) -> Result<Self, String> {
        let history = denoiser
            .latest_history()
            .ok_or_else(|| format!("памяти слоя нет после кадра (итог {:?})", denoiser.last_outcome()))?;
        let values = decode_values(
            &history.values.read_back_blocking().map_err(|error| error.to_string())?,
            history.precision,
        );
        let counts = decode_counts(&history.counts.read_back_blocking().map_err(|error| error.to_string())?);
        Ok(Self {
            precision: history.precision,
            values,
            counts,
        })
    }

    /// Сверка с памятью, которую записал эталон этого кадра (см. модуль).
    fn compare_with(&self, frame: u64, reference: &TemporalMemory, tally: &mut MemoryTally) {
        let gpu_counts: Vec<f32> = self.counts.iter().map(|count| count.frames).collect();
        let gpu_marks: Vec<SensorSaturation> = self.counts.iter().map(|count| count.saturation).collect();
        let geometry = reference.geometry();
        let cpu_marks: Vec<SensorSaturation> = (0..geometry.height())
            .flat_map(|y| (0..geometry.width()).map(move |x| (x, y)))
            .map(|(x, y)| reference.saturation().saturation(x, y))
            .collect();
        tally.compare(
            frame,
            self.precision,
            MemorySamples {
                values: &self.values,
                counts: &gpu_counts,
                marks: &gpu_marks,
            },
            MemorySamples {
                values: reference.linear_values().values(),
                counts: reference.counts().counts(),
                marks: &cpu_marks,
            },
        );
    }

    /// Та же память в виде памяти эталона (для эталона следующего кадра).
    fn into_reference_memory(self, geometry: PlaneGeometry) -> Result<TemporalMemory, String> {
        TemporalMemory::new(
            MosaicPlane::new(geometry, self.values).map_err(|error| error.to_string())?,
            CountPlane::new(geometry, self.counts.iter().map(|count| count.frames).collect())
                .map_err(|error| error.to_string())?,
            SaturationMap::new(geometry, self.counts.iter().map(|count| count.saturation).collect())
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())
    }
}

/// Совпал ли вид решения слоя (по итогу кадра) с решением учёта эталона.
pub(super) fn same_decision_kind(outcome: &TemporalOutcome, decision: &FrameDecision) -> bool {
    matches!(
        (outcome, decision),
        (TemporalOutcome::Folded { .. }, FrameDecision::Fold(_))
            | (TemporalOutcome::Restarted(_), FrameDecision::Restart(_))
    )
}

fn run(
    recipe: &TemporalRecipe,
    reference: &CpuReference,
    request: &StageParityRequest<'_>,
) -> Result<StageParityRecord, String> {
    let probe_config = StageParityProbeConfig {
        frame_size: request.frame_size,
        sequence: request.sequence,
        raw10_row_padding_bytes: 0,
    };
    let setup = BenchStageSetup {
        context: request.context,
        extent: ash::vk::Extent2D {
            width: request.frame_size.width,
            height: request.frame_size.height,
        },
        frame_slots: STAGE_PROBE_FRAME_SLOTS,
    };
    let mut stage = DenoiserBenchStage::new(&setup, *recipe).map_err(|error| error.to_string())?;
    let mut probe = StageParityProbe::new(request.context, probe_config, request.params.clone(), stage.access())
        .map_err(|error| error.to_string())?;
    let plane = ReferencePlane::new(&probe.meaning_facts())?;
    // Обе стороны начинают с одного сброса: слой — как перед кадрами отпечатка, эталон — тем же запросом.
    stage.reset_for_digest();
    let mut ledger = MemoryLedger::new();
    ledger.request_reset(denoise_model::MemoryResetCause::Seek);
    let mut tally = Tally::default();
    let mut memory_tally = MemoryTally::default();
    let (mut folded_frames, mut decision_mismatches) = (0u32, 0u32);
    let mut memory: Option<TemporalMemory> = None;
    let mut coverage = ParityCoverage::default();
    for frame_index in 0..u64::from(request.frames) {
        let StageProbeFrame { facts, input, output } = probe
            .run_frame_blocking(frame_index, &mut stage)
            .map_err(|error| error.to_string())?;
        let temporal = temporal_facts(&facts).map_err(|error| error.to_string())?;
        // Допуск совмещения — из параметров эталона (тех же, что получил слой): решения обязаны совпасть.
        let decision = ledger.decide(
            &FrameFacts {
                stream: &temporal.stream,
                sequence: temporal.sequence,
                noise: &temporal.noise,
                alignment: &temporal.alignment,
                exposure: temporal.exposure,
            },
            reference.params.alignment_tolerance,
        );
        let outcome = stage.denoiser().last_outcome();
        folded_frames += u32::from(matches!(outcome, TemporalOutcome::Folded { .. }));
        decision_mismatches += u32::from(!same_decision_kind(outcome, &decision));
        count_input_coverage(&mut coverage, &input, &plane.clip_levels);
        let mosaic = MosaicPlane::new(plane.geometry, input).map_err(|error| error.to_string())?;
        let expected = reference
            .variant
            .run_frame(
                &decision,
                FrameInput {
                    mosaic: &mosaic,
                    gains: &plane.gains,
                    clip: &plane.clips,
                },
                memory.as_ref(),
                &reference.params,
            )
            .map_err(|error| format!("эталон кадра {frame_index}: {error}"))?;
        tally.compare(frame_index, &output, expected.output.values());
        let written = GpuMemory::read(stage.denoiser())?;
        count_memory_coverage(&mut coverage, &written.values, &written.counts);
        written.compare_with(frame_index, &expected.memory, &mut memory_tally);
        // Следующий кадр эталона складывает с памятью GPU (пошаговая сверка, см. модуль).
        memory = Some(written.into_reference_memory(plane.geometry)?);
    }
    Ok(StageParityRecord {
        tolerance: OUTPUT_TOLERANCE_TEXT,
        width: request.frame_size.width,
        height: request.frame_size.height,
        frames: request.frames,
        folded_frames,
        // Первый кадр после сброса начинает память; все остальные обязаны сложиться (серия без ступени и без дыр).
        folds_required: request.frames.saturating_sub(1),
        max_abs: tally.max_abs,
        over_tolerance: tally.over_tolerance,
        nan_samples: tally.nan_samples,
        decision_mismatches,
        memory: memory_tally.mismatches,
        // Нарушение выхода важнее: память следующего кадра эталон берёт у GPU, выход — итог для пользователя.
        first_violation: tally.first_violation.or(memory_tally.first_violation),
        coverage,
    })
}
