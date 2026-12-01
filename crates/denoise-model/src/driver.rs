//! Эталон временного слоя на CPU по кадру: исполняет решение учёта ([`crate::ledger`]).
//!
//! Единицы памяти — линейный сигнал сенсора при опорной экспозиции, `m = плоскость / (g · r)`
//! ([`crate::exposure`]).
//!
//! * [`FrameDecision::Restart`] — выход = вход бит-в-бит; память = `вход / g` (опорная экспозиция
//!   теперь — экспозиция этого кадра, `r = 1`); карта накопления = 1 везде; метка насыщения — у
//!   насыщенных или обрезанных отсчётов входа. Правило не зовётся.
//! * [`FrameDecision::Fold`] — память, карта накопления и метки переносятся выборкой своего
//!   цвета, история переводится в единицы плоскости текущего кадра (`m · g · r`), правило
//!   складывает каждый отсчёт; выход — итог правила, память — `выход / (g · r)`, карта — число
//!   кадров правила.
//!
//! Метка насыщения записанной памяти: текущий отсчёт насыщен или обрезан, либо выход правила
//! насыщен (`выход / g` у порога). Правило не должно складывать насыщенную историю с честным
//! текущим отсчётом — для этого у него есть `WarpedHistory::saturation`.
//!
//! Инварианты карты накопления держит рамка, а не правило: правило, вернувшее нечисловое
//! значение или число кадров вне `1..=предел`, — ошибка с координатами, а не тихий зажим.

use noise_model::AppliedGain;

use crate::clip::{ClipLevel, SampleClip, SaturationLevel, SensorSaturation};
use crate::exposure::ExposureRatio;
use crate::ledger::{FoldAlignment, FoldPlan, FrameDecision};
use crate::memory::{FramePart, GeometryMismatch, SaturationMap, TemporalMemory};
use crate::params::TemporalParams;
use crate::plane::{ClipPlane, CountPlane, GainPlane, MosaicPlane, PlaneGeometry};
use crate::rule::{FoldedSample, SameColourNeighbourhood, SampleContext, TemporalRule, WarpedHistory};
use crate::sampler::{HistoryWarp, sample_history};

/// Текущий кадр для эталона.
#[derive(Debug, Clone, Copy)]
pub struct FrameInput<'a> {
    /// Мозаика плоскости шва.
    pub mosaic: &'a MosaicPlane,
    /// Усиление каждого отсчёта этого кадра (виньетирование × баланс); конечное и > 0 —
    /// проверено `GainPlane::new`.
    pub gains: &'a GainPlane,
    /// Уровень обрезки КАЖДОГО отсчёта (у основ тона в рабочем пространстве он свой в каждой точке, как
    /// `plane_clip_level(xy)` шейдера).
    pub clip: &'a ClipPlane,
}

/// Итог кадра.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameResult {
    /// Выход слоя в единицах плоскости текущего кадра.
    pub output: MosaicPlane,
    /// Новая память (её карта накопления — карта выхода для пространственного слоя).
    pub memory: TemporalMemory,
}

/// Почему кадр не обработан.
#[derive(Debug, thiserror::Error)]
pub enum DriverError<E: std::error::Error + 'static> {
    #[error(transparent)]
    Geometry(#[from] GeometryMismatch),
    /// Решение «сложить», а памяти нет: учёт и исполнитель разошлись.
    #[error("решение «сложить», а памяти нет")]
    MissingMemory,
    /// Вход в единицах памяти (`вход / g`) вышел за конечные числа (усиление почти ноль).
    #[error("отсчёт ({x}, {y}) = {value} не представим в единицах памяти")]
    InputOutsideMemoryRange { x: u32, y: u32, value: f32 },
    /// Правило вернуло ошибку.
    #[error("правило сложения отказало в ({x}, {y}): {error}")]
    Rule {
        x: u32,
        y: u32,
        #[source]
        error: E,
    },
    /// Правило нарушило инвариант выхода.
    #[error("правило сложения нарушило инвариант в ({x}, {y}): {violation:?} (значение {value}, кадров {count})")]
    RuleBrokeInvariant {
        x: u32,
        y: u32,
        violation: RuleViolation,
        value: f32,
        count: f32,
    },
}

/// Какой инвариант выхода нарушен.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleViolation {
    /// Значение выхода нечисловое.
    NonFiniteValue,
    /// Число кадров вне `1..=предел`.
    CountOutsideLimit,
    /// Значение в единицах памяти (`выход / (g · r)`) вышло за конечные числа.
    MemoryOverflow,
    /// Правило ячейки вернуло итог для отсчёта вне плоскости или не вернуло его для отсчёта внутри
    /// ([`crate::cell_driver`]).
    CellShapeMismatch,
}

/// Обработать кадр по решению учёта. `memory` — память прошлого кадра (нужна только для сложения).
pub fn run_frame<R: TemporalRule>(
    decision: &FrameDecision,
    input: FrameInput<'_>,
    memory: Option<&TemporalMemory>,
    params: &TemporalParams,
    rule: &R,
) -> Result<FrameResult, DriverError<R::Error>> {
    match checked_decision(decision, input, memory)? {
        CheckedDecision::Restart => restart(input, params.saturation),
        CheckedDecision::Fold { plan, memory } => fold(plan, input, memory, params, rule),
    }
}

/// Решение учёта, проверенное против входа и памяти.
pub(crate) enum CheckedDecision<'a> {
    Restart,
    Fold {
        plan: &'a FoldPlan,
        memory: &'a TemporalMemory,
    },
}

/// Общие проверки обеих рамок: геометрия усилений, наличие и геометрия памяти для сложения.
pub(crate) fn checked_decision<'a, E: std::error::Error + 'static>(
    decision: &'a FrameDecision,
    input: FrameInput<'_>,
    memory: Option<&'a TemporalMemory>,
) -> Result<CheckedDecision<'a>, DriverError<E>> {
    let geometry = *input.mosaic.geometry();
    if *input.gains.geometry() != geometry {
        return Err(GeometryMismatch { part: FramePart::Gains }.into());
    }
    if *input.clip.geometry() != geometry {
        return Err(GeometryMismatch { part: FramePart::Clip }.into());
    }
    match decision {
        FrameDecision::Restart(_) => Ok(CheckedDecision::Restart),
        FrameDecision::Fold(plan) => {
            let memory = memory.ok_or(DriverError::MissingMemory)?;
            if *memory.geometry() != geometry {
                return Err(GeometryMismatch {
                    part: FramePart::MemoryValues,
                }
                .into());
            }
            Ok(CheckedDecision::Fold { plan, memory })
        }
    }
}

/// Начало памяти: выход — копия входа, память — вход в линейных единицах, один кадр везде.
pub(crate) fn restart<E: std::error::Error + 'static>(
    input: FrameInput<'_>,
    saturation: SaturationLevel,
) -> Result<FrameResult, DriverError<E>> {
    let geometry = *input.mosaic.geometry();
    let mut linear_values = Vec::with_capacity(geometry.sample_count());
    let mut marks = Vec::with_capacity(geometry.sample_count());
    for y in 0..geometry.height() {
        for x in 0..geometry.width() {
            let value = input.mosaic.value(x, y);
            let gain = input.gains.gain(x, y);
            let memory_value = ExposureRatio::UNITY.plane_to_memory(value, gain);
            if !memory_value.is_finite() {
                return Err(DriverError::InputOutsideMemoryRange { x, y, value });
            }
            linear_values.push(memory_value);
            marks.push(written_saturation(
                value,
                value,
                gain,
                input.clip.level(x, y),
                saturation,
            ));
        }
    }
    Ok(FrameResult {
        output: input.mosaic.clone(),
        memory: memory_from_checked(geometry, linear_values, CountPlane::single_frame(geometry), marks),
    })
}

/// Сложение кадра с памятью по отсчётам (порядок вызовов правила — по строкам).
fn fold<R: TemporalRule>(
    plan: &FoldPlan,
    input: FrameInput<'_>,
    memory: &TemporalMemory,
    params: &TemporalParams,
    rule: &R,
) -> Result<FrameResult, DriverError<R::Error>> {
    let frame = FoldFrame::new(plan, input, memory, params);
    let geometry = frame.geometry();
    let mut written = FoldedPlanes::new(geometry);
    for y in 0..geometry.height() {
        for x in 0..geometry.width() {
            let context = frame.sample_context(x, y);
            let folded = rule.fold(&context).map_err(|error| DriverError::Rule { x, y, error })?;
            frame.write(x, y, folded, &mut written)?;
        }
    }
    Ok(written.into_result(geometry))
}

/// Общее для всех отсчётов кадра сложения: вход, план, параметры и чтение истории. Её же берёт рамка по
/// ячейкам ([`crate::cell_driver`]), чтобы контекст отсчёта и запись итога не расходились между рамками.
pub(crate) struct FoldFrame<'a> {
    plan: &'a FoldPlan,
    input: FrameInput<'a>,
    params: &'a TemporalParams,
    history: HistoryReader<'a>,
}

impl<'a> FoldFrame<'a> {
    pub(crate) fn new(
        plan: &'a FoldPlan,
        input: FrameInput<'a>,
        memory: &'a TemporalMemory,
        params: &'a TemporalParams,
    ) -> Self {
        let warp = match plan.alignment {
            FoldAlignment::AssumedStatic => HistoryWarp::Identity,
            FoldAlignment::Motion { transform, .. } => HistoryWarp::Transform(transform),
        };
        Self {
            plan,
            input,
            params,
            history: HistoryReader {
                memory,
                warp,
                exposure_ratio: plan.exposure_ratio,
                params,
            },
        }
    }

    pub(crate) fn geometry(&self) -> PlaneGeometry {
        *self.input.mosaic.geometry()
    }

    /// Контекст отсчёта `(x, y)` (координаты внутри плоскости).
    pub(crate) fn sample_context(&self, x: u32, y: u32) -> SampleContext<'a> {
        let geometry = self.geometry();
        let gain = self.input.gains.gain(x, y);
        let current = self.input.mosaic.value(x, y);
        let clip = self.input.clip.level(x, y);
        SampleContext {
            x,
            y,
            colour: geometry.colour_at(x, y),
            quad: geometry.quad_position(x, y),
            current,
            gain,
            current_clip: clip.classify(current),
            current_saturation: self.params.saturation.classify(linear_signal(current, gain)),
            neighbours: neighbourhood(self.input.mosaic, x, y),
            history: self.history.read(x, y, gain, clip),
            exposure_ratio: self.plan.exposure_ratio,
            alignment: self.plan.alignment,
            limit: self.params.limit,
            noise: &self.plan.noise,
        }
    }

    /// Проверить итог правила в `(x, y)` и записать выход, память, число кадров и метку насыщения.
    pub(crate) fn write<E: std::error::Error + 'static>(
        &self,
        x: u32,
        y: u32,
        folded: FoldedSample,
        written: &mut FoldedPlanes,
    ) -> Result<(), DriverError<E>> {
        let gain = self.input.gains.gain(x, y);
        let current = self.input.mosaic.value(x, y);
        let memory_value = checked_memory_value(folded, gain, self.params, self.plan, x, y)?;
        let index = self.geometry().index(x, y);
        written.output[index] = folded.value;
        written.linear_values[index] = memory_value;
        written.counts[index] = folded.count;
        written.marks[index] = written_saturation(
            current,
            folded.value,
            gain,
            self.input.clip.level(x, y),
            self.params.saturation,
        );
        Ok(())
    }
}

/// Плоскости итога кадра сложения, заполняемые по индексу (рамка по строкам и рамка по ячейкам обходят
/// отсчёты в разном порядке). Каждый отсчёт обязан быть записан ровно один раз — это держат рамки.
pub(crate) struct FoldedPlanes {
    output: Vec<f32>,
    linear_values: Vec<f32>,
    counts: Vec<f32>,
    marks: Vec<SensorSaturation>,
}

impl FoldedPlanes {
    pub(crate) fn new(geometry: PlaneGeometry) -> Self {
        let samples = geometry.sample_count();
        Self {
            output: vec![0.0; samples],
            linear_values: vec![0.0; samples],
            counts: vec![0.0; samples],
            marks: vec![SensorSaturation::Unsaturated; samples],
        }
    }

    pub(crate) fn into_result(self, geometry: PlaneGeometry) -> FrameResult {
        FrameResult {
            output: MosaicPlane::from_checked(geometry, self.output),
            memory: memory_from_checked(
                geometry,
                self.linear_values,
                CountPlane::from_checked(geometry, self.counts),
                self.marks,
            ),
        }
    }
}

/// Чтение перенесённой истории одного кадра сложения: что общее у всех отсчётов кадра.
struct HistoryReader<'a> {
    memory: &'a TemporalMemory,
    warp: HistoryWarp,
    exposure_ratio: ExposureRatio,
    params: &'a TemporalParams,
}

impl HistoryReader<'_> {
    /// История отсчёта `(x, y)` с усилением `gain` в единицах плоскости текущего кадра; обрезка — уровень `clip`
    /// отсчёта ЦЕЛИ (с ним история сравнивается в этом кадре).
    fn read(&self, x: u32, y: u32, gain: AppliedGain, clip: ClipLevel) -> Option<WarpedHistory> {
        let sample = sample_history(self.memory, self.warp, self.params.sampler, x, y)?;
        let value = self.exposure_ratio.memory_to_plane(sample.value, gain);
        // Насыщена, если помечена при записи ИЛИ при текущей экспозиции дошла бы до порога.
        let saturation = match sample.saturation {
            SensorSaturation::Saturated => SensorSaturation::Saturated,
            SensorSaturation::Unsaturated => self
                .params
                .saturation
                .classify(self.exposure_ratio.memory_to_current_linear(sample.value)),
        };
        Some(WarpedHistory {
            value,
            count: sample.count,
            clip: clip.classify(value),
            saturation,
        })
    }
}

/// Линейный сигнал отсчёта плоскости: `плоскость / g`.
fn linear_signal(plane_value: f32, gain: AppliedGain) -> f64 {
    f64::from(plane_value) / gain.value()
}

/// Метка насыщения записываемой памяти: вход насыщен или обрезан, либо записанное значение насыщено.
fn written_saturation(
    current: f32,
    written: f32,
    gain: AppliedGain,
    clip: ClipLevel,
    saturation: SaturationLevel,
) -> SensorSaturation {
    let current_untrusted = clip.classify(current) == SampleClip::AtOrAboveClip
        || saturation.classify(linear_signal(current, gain)) == SensorSaturation::Saturated;
    if current_untrusted {
        SensorSaturation::Saturated
    } else {
        saturation.classify(linear_signal(written, gain))
    }
}

/// Память из значений, уже проверенных рамкой (геометрия у всех частей одна по построению).
fn memory_from_checked(
    geometry: PlaneGeometry,
    linear_values: Vec<f32>,
    counts: CountPlane,
    marks: Vec<SensorSaturation>,
) -> TemporalMemory {
    TemporalMemory::from_checked(
        MosaicPlane::from_checked(geometry, linear_values),
        counts,
        SaturationMap::from_checked(geometry, marks),
    )
}

/// Проверить итог правила и вернуть значение для памяти (линейные опорные единицы).
fn checked_memory_value<E: std::error::Error + 'static>(
    folded: FoldedSample,
    gain: AppliedGain,
    params: &TemporalParams,
    plan: &FoldPlan,
    x: u32,
    y: u32,
) -> Result<f32, DriverError<E>> {
    let broken = |violation| DriverError::RuleBrokeInvariant {
        x,
        y,
        violation,
        value: folded.value,
        count: folded.count,
    };
    if !folded.value.is_finite() {
        return Err(broken(RuleViolation::NonFiniteValue));
    }
    if !params.limit.admits(folded.count) {
        return Err(broken(RuleViolation::CountOutsideLimit));
    }
    let memory_value = plan.exposure_ratio.plane_to_memory(folded.value, gain);
    if !memory_value.is_finite() {
        return Err(broken(RuleViolation::MemoryOverflow));
    }
    Ok(memory_value)
}

/// Соседи 3×3 своего цвета текущего кадра; за краем — `None`.
fn neighbourhood(mosaic: &MosaicPlane, x: u32, y: u32) -> SameColourNeighbourhood {
    let geometry: &PlaneGeometry = mosaic.geometry();
    SameColourNeighbourhood::from_lookup(|horizontal, vertical| {
        let neighbour_x = i64::from(x) + horizontal.plane_offset();
        let neighbour_y = i64::from(y) + vertical.plane_offset();
        // Внутри плоскости координаты неотрицательны и меньше u32::MAX: приведение точное.
        geometry
            .contains(neighbour_x, neighbour_y)
            .then(|| mosaic.value(neighbour_x as u32, neighbour_y as u32))
    })
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
