//! Работа «посчитать меры»: эталон из кадров серии, которые не меряем, потом измеряемые кадры по порядку через
//! набор A со срезом мозаики, меры `denoise-metrics`, таблица.
//!
//! # Порядок и честность
//! 1. **Эталон.** Кадры `M..N` серии идут через сторону набора A (стадии включены как есть), в эталон берётся срез
//!    «до» — значения до стадий. Эталон — среднее этих кадров; кадры, которые меряем, в него не входят (иначе их шум
//!    коррелирует с эталоном).
//! 2. **Измерение.** Кадры `0..M` по порядку, память стадий в начале сбрасывается (DN27: каждый кадр честно и по
//!    порядку). Для каждого кадра [`FrameMeter::measure`] получает «до» и «после» из среза; те же плоскости питают
//!    [`FlickerAccumulator`] «до» и «после».
//! 3. **Таблица.** Меры кадров усредняются ([`super::measure_table`]).
//!
//! # Отмена
//! Перед каждым кадром работа спрашивает [`MeasureControl::should_stop`]. «Стоп» даёт [`MeasureEnd::Interrupted`] с
//! ходом работы и без таблицы: полуготовые числа за готовые не выдаются. Срез набора A снимается в любом случае.
//!
//! # Чего меры не видят
//! Плоскость шва — после уровней: отрицательные отсчёты обрезаны нулём, баланс белого применён (контракт
//! `MosaicStage`). Меры в глубоких тенях поэтому считаются по обрезанному шуму.

use std::time::Instant;

use denoise_metrics::{
    CfaLayout, FlickerAccumulator, FrameMeasures, FrameMeter, MeasureSettings, MetricsError, MosaicPlane,
    ReferenceBuilder,
};
use isp_model::cfa::{BayerPattern, RgbChannel};

use super::api::{IspPath, SettingsSlot, SideSource};
use super::frame_job::{FrameJobError, GpuKit, OpenSeries, run_frame};
use super::measure_api::{MeasureConditions, MeasurePhase, MeasureProgress, MeasureRequest, MeasureTable};
use super::measure_table::build_table;
use crate::gpu::mosaic_tap::{MosaicTap, TapDemand, TapError};

/// Сколько кадров нужно и измеряемой части, и эталону: меры мерцания и шум эталона считаются не меньше чем по двум.
pub const MIN_FRAMES_PER_PART: u64 = 2;

/// Кто управляет работой: просит остановиться и принимает отчёты о ходе.
pub(crate) trait MeasureControl {
    /// Нужно ли прервать работу (звать перед каждым кадром).
    fn should_stop(&mut self) -> bool;
    /// Ход работы (после каждого кадра, до первого кадра части — с `done = 0`).
    fn report(&mut self, progress: MeasureProgress);
}

/// Чем кончилась работа.
#[derive(Debug)]
pub(crate) enum MeasureEnd {
    /// Таблица готова.
    Finished(Box<MeasureTable>),
    /// Остановили на этом месте: таблицы нет.
    Interrupted(MeasureProgress),
}

/// Работа не удалась.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MeasureJobError {
    /// Кадров мало для эталона и измерения.
    #[error(
        "в серии {frames} кадров, измеряем {measured}, на эталон остаётся {reference}: нужно не меньше {MIN_FRAMES_PER_PART} в каждой части"
    )]
    TooFewFrames {
        /// Кадров в серии.
        frames: u64,
        /// Сколько хотели мерить.
        measured: u64,
        /// Сколько осталось эталону.
        reference: u64,
    },
    /// Кадр не обработался.
    #[error(transparent)]
    Frame(#[from] FrameJobError),
    /// Срез мозаики не прочитался.
    #[error(transparent)]
    Tap(#[from] TapError),
    /// Мера отказала.
    #[error("меры: {0}")]
    Metrics(#[from] MetricsError),
    /// У стороны набора A нет среза (внутренняя ошибка порядка вызовов).
    #[error("у набора A нет среза мозаики")]
    NoTap,
}

/// Какие кадры серии измеряются, а какие идут в эталон. Диапазоны не пересекаются: кадр, который меряем, в эталон
/// не входит (иначе его шум коррелировал бы с эталоном).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FramePlan {
    /// Измеряемые кадры: первые `M` кадров серии.
    pub measured: std::ops::Range<u64>,
    /// Кадры эталона: сразу за измеряемыми.
    pub reference: std::ops::Range<u64>,
}

impl FramePlan {
    /// Делит серию. По умолчанию меряется половина (с округлением вниз), остальное — эталон; потолок эталона режет
    /// только лишнее.
    pub(crate) fn new(frame_count: u64, request: MeasureRequest) -> Result<Self, MeasureJobError> {
        let measured = request.measured_frames.unwrap_or(frame_count / 2);
        let available = frame_count.saturating_sub(measured);
        let reference = request
            .reference_frames
            .map_or(available, |wanted| wanted.min(available));
        if measured < MIN_FRAMES_PER_PART || reference < MIN_FRAMES_PER_PART {
            return Err(MeasureJobError::TooFewFrames {
                frames: frame_count,
                measured,
                reference,
            });
        }
        Ok(Self {
            measured: 0..measured,
            reference: measured..measured + reference,
        })
    }

    fn measured_count(&self) -> u64 {
        self.measured.end - self.measured.start
    }

    fn reference_count(&self) -> u64 {
        self.reference.end - self.reference.start
    }
}

/// Раскладка CFA мер по раскладке ISP продукта: по цветам первого квадрата 2×2 (BGGR у всех камер OnePlus 11).
pub(crate) fn cfa_layout_of(pattern: BayerPattern) -> CfaLayout {
    match (pattern.channel_at(0, 0), pattern.channel_at(1, 0)) {
        (RgbChannel::Red, _) => CfaLayout::Rggb,
        (RgbChannel::Blue, _) => CfaLayout::Bggr,
        (RgbChannel::Green, RgbChannel::Red) => CfaLayout::Grbg,
        (RgbChannel::Green, _) => CfaLayout::Gbrg,
    }
}

/// Какую плоскость среза взять.
#[derive(Debug, Clone, Copy)]
enum TapPlane {
    Before,
    After,
}

/// Что нужно, чтобы превратить срез в плоскость мер.
struct PlaneShape {
    width: usize,
    height: usize,
    layout: CfaLayout,
}

/// Считает меры (см. модуль). Срез набора A включается на время работы и снимается в любом исходе.
pub(crate) fn run_measures(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    request: MeasureRequest,
    control: &mut dyn MeasureControl,
) -> Result<MeasureEnd, MeasureJobError> {
    let plan = FramePlan::new(series.source.frame_count(), request)?;
    series.sides.set_tap_demand(SettingsSlot::A, TapDemand::Wanted);
    let result = run_with_tap(kit, series, &plan, control);
    series.sides.set_tap_demand(SettingsSlot::A, TapDemand::Off);
    result
}

fn run_with_tap(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    plan: &FramePlan,
    control: &mut dyn MeasureControl,
) -> Result<MeasureEnd, MeasureJobError> {
    let (measured, reference_count) = (plan.measured_count(), plan.reference_count());
    let extent = series.isp.layout().output_extent();
    let shape = PlaneShape {
        width: extent.width as usize,
        height: extent.height as usize,
        layout: cfa_layout_of(series.isp.pattern()),
    };

    // 1. Эталон из кадров, которые не меряем.
    let mut builder = ReferenceBuilder::new();
    for (done, index) in plan.reference.clone().enumerate() {
        let progress = MeasureProgress {
            phase: MeasurePhase::Reference,
            done: done as u64,
            total: reference_count,
        };
        if control.should_stop() {
            return Ok(MeasureEnd::Interrupted(progress));
        }
        control.report(progress);
        process_frame(kit, series, index, done == 0)?;
        builder.add_frame(&read_plane(series, &shape, TapPlane::Before)?)?;
    }
    let reference = builder.finish()?;

    // 2. Измеряемые кадры по порядку.
    let settings = MeasureSettings::default();
    let meter = FrameMeter::new(&reference, settings)?;
    let mut flicker_before = FlickerAccumulator::new(&reference, &settings.zone_thresholds)?;
    let mut flicker_after = FlickerAccumulator::new(&reference, &settings.zone_thresholds)?;
    let mut frame_measures: Vec<FrameMeasures> = Vec::new();
    let started = Instant::now();
    for index in plan.measured.clone() {
        let progress = MeasureProgress {
            phase: MeasurePhase::Measuring,
            done: index,
            total: measured,
        };
        if control.should_stop() {
            return Ok(MeasureEnd::Interrupted(progress));
        }
        control.report(progress);
        // Память стадий начинается заново в первом измеряемом кадре; дальше кадры идут подряд.
        process_frame(kit, series, index, index == 0)?;
        let before = read_plane(series, &shape, TapPlane::Before)?;
        let after = read_plane(series, &shape, TapPlane::After)?;
        frame_measures.push(meter.measure(&before, &after)?);
        flicker_before.add_frame(&before)?;
        flicker_after.add_frame(&after)?;
    }
    let elapsed_ms = started.elapsed().as_secs_f64() * 1.0e3;
    let flicker_before = flicker_before.finish()?;
    let flicker_after = flicker_after.finish()?;

    // 3. Таблица.
    let gaps = (1..measured)
        .filter(|index| series.source.gap_before(*index).is_some())
        .count();
    let conditions = MeasureConditions {
        measured_frames: measured as usize,
        reference_frames: reference_count as usize,
        flicker_pairs: flicker_before.frame_pairs,
        gaps_in_measured_frames: gaps,
        milliseconds_per_measured_frame: elapsed_ms / measured as f64,
    };
    Ok(MeasureEnd::Finished(Box::new(build_table(
        conditions,
        &frame_measures,
        &flicker_before,
        &flicker_after,
    ))))
}

/// Кадр `index` через сторону набора A (стадии как в наборе), без картинки окна.
fn process_frame(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    index: u64,
    reset_memory: bool,
) -> Result<(), MeasureJobError> {
    run_frame(
        kit,
        series,
        index,
        reset_memory,
        None,
        &[SideSource::SetA],
        IspPath::Quality,
    )?;
    Ok(())
}

/// Плоскость среза набора A как плоскость мер.
fn read_plane(series: &OpenSeries, shape: &PlaneShape, which: TapPlane) -> Result<MosaicPlane, MeasureJobError> {
    let tap: &MosaicTap = series
        .sides
        .existing_quality(SideSource::SetA)
        .and_then(|side| side.tap())
        .ok_or(MeasureJobError::NoTap)?;
    let samples = match which {
        TapPlane::Before => tap.read_before_blocking()?,
        TapPlane::After => tap.read_after_blocking()?,
    };
    Ok(MosaicPlane::new(shape.width, shape.height, shape.layout, samples)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_split_measures_half_and_the_rest_is_the_reference() {
        let plan = FramePlan::new(20, MeasureRequest::default()).unwrap();
        assert_eq!((plan.measured, plan.reference), (0..10, 10..20));
        let odd = FramePlan::new(9, MeasureRequest::default()).unwrap();
        assert_eq!((odd.measured, odd.reference), (0..4, 4..9));
        let six = FramePlan::new(
            20,
            MeasureRequest {
                measured_frames: Some(6),
                ..MeasureRequest::default()
            },
        )
        .unwrap();
        assert_eq!((six.measured, six.reference), (0..6, 6..20));
        // Потолок эталона режет только лишнее: просили больше, чем осталось, — берётся всё оставшееся.
        let capped = |wanted| MeasureRequest {
            measured_frames: Some(6),
            reference_frames: Some(wanted),
        };
        assert_eq!(FramePlan::new(20, capped(5)).unwrap().reference, 6..11);
        assert_eq!(FramePlan::new(20, capped(50)).unwrap().reference, 6..20);
        // Кадры, которые меряем, в эталон не входят ни при каких запросах.
        for frames in [4, 9, 20, 181] {
            let plan = FramePlan::new(frames, MeasureRequest::default()).unwrap();
            assert!(
                plan.measured.end <= plan.reference.start,
                "{frames}: диапазоны пересеклись"
            );
            assert!(plan.reference.end <= frames);
        }
        assert!(matches!(
            FramePlan::new(20, capped(1)),
            Err(MeasureJobError::TooFewFrames { reference: 1, .. })
        ));
    }

    #[test]
    fn a_series_too_short_for_either_part_is_refused_with_the_numbers() {
        for (frames, measured) in [(3, None), (4, Some(3)), (4, Some(1)), (10, Some(9)), (0, None)] {
            let error = FramePlan::new(
                frames,
                MeasureRequest {
                    measured_frames: measured,
                    ..MeasureRequest::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(error, MeasureJobError::TooFewFrames { .. }),
                "{frames} {measured:?}"
            );
        }
        let text = FramePlan::new(3, MeasureRequest::default()).unwrap_err().to_string();
        assert!(text.contains("3 кадров") && text.contains("не меньше 2"), "{text}");
    }

    #[test]
    fn every_bayer_pattern_maps_to_the_metrics_layout_with_the_same_colours() {
        for (pattern, layout) in [
            (BayerPattern::RGGB, CfaLayout::Rggb),
            (BayerPattern::BGGR, CfaLayout::Bggr),
            (BayerPattern::GRBG, CfaLayout::Grbg),
            (BayerPattern::GBRG, CfaLayout::Gbrg),
        ] {
            assert_eq!(cfa_layout_of(pattern), layout);
        }
    }
}
