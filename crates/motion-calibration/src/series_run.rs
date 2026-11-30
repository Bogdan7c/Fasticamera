//! Замер одной серии целиком: кадры читаются по одному (пирамида прошлого кадра переиспользуется),
//! каждая пара меряется и копится в перебор часов, затем всё сводится в отчёт серии.

use std::path::Path;

use camera_motion::{DeviceMotionProfile, FrameTiming};

use crate::area_config::fit_image_config;
use crate::clock_scan::{ClockScanResult, ClockScanner, ScanObservation};
use crate::error::MeasureError;
use crate::pair::PairMeasurer;
use crate::pair_record::{PairAdjacency, PairRecord};
use crate::probes::{Probe, Shift};
use crate::report::SeriesReport;
use crate::series_source::{AnalysedArea, PreparedFrame, SeriesFacts, open_series};
use crate::series_summary::{SeriesInputs, summarize_series};
use crate::settings::MeasureSettings;
use noise_calibration::SeriesEntry;

/// Параметры запуска, не относящиеся к порогам.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunOptions {
    /// Ограничитель числа пар на серию (для быстрых прогонов).
    pub max_pairs: Option<usize>,
    /// Класть в отчёт записи всех пар.
    pub pair_details: bool,
}

/// Меряет серию.
pub fn analyze_series(
    series_root: &Path,
    entry: &SeriesEntry,
    profile: &DeviceMotionProfile,
    settings: &MeasureSettings,
    options: RunOptions,
) -> Result<SeriesReport, MeasureError> {
    let (facts, mut frames) = open_series(series_root, entry, profile)?;
    let image_config =
        fit_image_config(&settings.motion.image, facts.window_width, facts.window_height).ok_or_else(|| {
            MeasureError::Unusable {
                series_id: entry.series_id.clone(),
                reason: format!(
                    "окно {}×{} слишком мало для совмещения",
                    facts.window_width, facts.window_height
                ),
            }
        })?;
    let mut image_config = image_config;
    if matches!(facts.area, AnalysedArea::Crop { .. }) {
        // Вырезки штативных серий тёмные и почти без фактуры: с порогом полного кадра картинка не
        // сошлась бы нигде, и дно оценки по ISO осталось бы пустым.
        image_config.min_tile_information *= settings.crop_texture_relaxation;
    }
    let measurer =
        PairMeasurer::new(&facts, settings, image_config).map_err(|source| MeasureError::MotionSettings {
            series_id: entry.series_id.clone(),
            source,
        })?;
    let mut scanner = ClockScanner::new(&settings.clock_scan);
    let total_pairs = frames.frame_count().saturating_sub(1);
    let measured_pairs = options.max_pairs.map_or(total_pairs, |limit| limit.min(total_pairs));
    let center = measurer.layout().point(Probe::Center);

    let mut pairs: Vec<PairRecord> = Vec::with_capacity(measured_pairs);
    let mut previous = frames.prepare_frame(0, &image_config)?;
    for position in 1..=measured_pairs {
        let current = frames.prepare_frame(position, &image_config)?;
        let record = measurer.measure(&previous, &current);
        if let Some(observation) = scan_candidate(&record, &previous, &current, &facts)
            && observation.shift_px >= settings.scan_min_pair_shift_px
        {
            scanner.observe(&ScanObservation {
                geometry: &facts.geometry,
                base_config: &settings.motion.gyro,
                reference: observation.reference,
                target: observation.target,
                samples: measurer.gyro_around(observation.reference, observation.target),
                center,
                image_center: observation.image_center,
            });
        }
        pairs.push(record);
        previous = current;
    }
    let (first_nanos, last_nanos) = frames.time_span_nanos();
    let clock_scan = match facts.area {
        AnalysedArea::WholeFrame => scanner.finish(),
        AnalysedArea::Crop { .. } => ClockScanResult::NotEstimated {
            reason: "анализируется вырезка кадра: гироскоп с ней не сверяется".to_owned(),
        },
    };
    Ok(summarize_series(SeriesInputs {
        source: &facts,
        settings,
        pairs,
        left_out_by_limit: total_pairs - measured_pairs,
        clock_scan,
        gyro_motion: facts.gyro.motion_facts(first_nanos, last_nanos),
        include_pair_details: options.pair_details,
    }))
}

/// Пара, пригодная для перебора часов: соседние кадры целого кадра, картинка сошлась, метки времени есть.
struct ScanCandidate<'a> {
    reference: &'a FrameTiming,
    target: &'a FrameTiming,
    image_center: Shift,
    shift_px: f64,
}

fn scan_candidate<'a>(
    record: &PairRecord,
    previous: &'a PreparedFrame,
    current: &'a PreparedFrame,
    facts: &SeriesFacts,
) -> Option<ScanCandidate<'a>> {
    if record.adjacency != PairAdjacency::Adjacent || facts.area != AnalysedArea::WholeFrame {
        return None;
    }
    // Часы сверяются только с правдой — картинкой «с нуля». Пары без неё пропускаются: совмещение от
    // подсказки гироскопа начато с поправкой часов профиля и тянуло бы оценку к ней.
    let image_center = record.image_center()?;
    Some(ScanCandidate {
        reference: previous.timing.as_ref().ok()?,
        target: current.timing.as_ref().ok()?,
        image_center,
        shift_px: image_center.norm(),
    })
}
