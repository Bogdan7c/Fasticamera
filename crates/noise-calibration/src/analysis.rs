//! Анализ одной серии: временная статистика областей, мерцание и его поправка, корзины,
//! неподвижный узор, полосы, корреляции, чёрный и горячие пиксели, коррекция угла.
//!
//! Модуль считает; читает диск [`crate::loader`], объединяет серии в группы [`crate::aggregate`].

use noise_model::{FrameNoiseFacts, NoiseModelOutcome, NoiseModelSource, QuadPosition};

use crate::bands::measure_bands_and_correlations;
use crate::binning::{BinSet, BinningMode, bin_region};
use crate::corner::{CornerCorrectedBins, bin_corrected_corner};
use crate::dark::measure_dark;
use crate::defect_map::{DefectMapSource, DefectMaps};
use crate::error::CalibrationError;
use crate::fixed_pattern::{measure_dsnu, measure_prnu};
use crate::flicker::{FlickerAssessment, analyze_flicker};
use crate::index::SceneKind;
use crate::loader::{LoadedSeries, RegionFrames, RegionRole};
use crate::noisy_pixels::{NoisyPixelReport, measure_noisy_pixels};
use crate::report::{FitData, ProfileReport, RegionReport, SeriesReport, VarianceEffect};
use crate::settings::AnalysisSettings;
use crate::temporal::{FrameCorrection, SplitAccumulators, TemporalStats};

/// Корзины области по трём наборам кадров: все, первая половина, вторая половина.
#[derive(Debug, Clone, Default)]
pub struct HalvesBins {
    /// По всем кадрам.
    pub all: BinSet,
    /// По первой половине.
    pub first_half: BinSet,
    /// По второй половине.
    pub second_half: BinSet,
}

impl HalvesBins {
    /// Складывает корзины другой области.
    pub fn absorb(&mut self, other: &Self) {
        self.all.absorb(&other.all);
        self.first_half.absorb(&other.first_half);
        self.second_half.absorb(&other.second_half);
    }

    /// Складывает точки другой области, нумеруя их: точки разных серий и областей не склеиваются.
    pub fn absorb_numbering_points(&mut self, other: &Self, ordinal: u32) {
        self.all.absorb_numbering_points(&other.all, ordinal);
        self.first_half.absorb_numbering_points(&other.first_half, ordinal);
        self.second_half.absorb_numbering_points(&other.second_half, ordinal);
    }
}

/// Что область отдаёт в объединение по группам.
#[derive(Debug, Clone)]
pub struct RegionPooling {
    /// Роль области.
    pub role: RegionRole,
    /// Корзины.
    pub bins: HalvesBins,
    /// Корзины по сигналу: ТОЛЬКО диагностика (края распределения средних смещены выбором по выборочному
    /// среднему), в подгонку и в ворота не идут.
    pub diagnostic_bins: BinSet,
    /// Корзины усиленного угла (только угол ровного поля).
    pub corner_corrected: Option<CornerCorrectedBins>,
    /// Доля шумных пикселей области (если есть эталонная модель).
    pub noisy: Option<NoisyPixelReport>,
}

/// Результат анализа серии: отчёт и то, что нужно объединению.
#[derive(Debug, Clone)]
pub struct SeriesAnalysis {
    /// Отчёт по серии.
    pub report: SeriesReport,
    /// Эталонная модель серии (профиль телефона или таблица устройства — как выбрано источником) для ворот.
    pub model: NoiseModelOutcome,
    /// Данные областей для объединения.
    pub pooling: Vec<RegionPooling>,
}

/// Анализирует загруженную серию.
pub fn analyze_series(
    loaded: &LoadedSeries,
    settings: &AnalysisSettings,
    defect_maps: &DefectMaps,
    model_source: &NoiseModelSource,
) -> Result<SeriesAnalysis, CalibrationError> {
    let facts = &loaded.facts;
    if facts.frame_count < 4 {
        return Err(CalibrationError::Unusable {
            series_id: loaded.entry.series_id.clone(),
            reason: format!("кадров {}: для половин и дисперсии нужно хотя бы 4", facts.frame_count),
        });
    }
    // ISO группы: индекс, а при `auto` — первое ISO из кадров серии. Без него группу не составить.
    let iso = loaded
        .entry
        .iso
        .or_else(|| facts.iso_values.first().copied())
        .ok_or_else(|| CalibrationError::Unusable {
            series_id: loaded.entry.series_id.clone(),
            reason: "ISO неизвестен: в индексе `auto`, а в кадрах результата его нет".to_owned(),
        })?;
    let scene = loaded.entry.scene_kind();
    // Эталонная модель: единый источник (профиль телефона или таблица) по камере, ISO и профилю кадров серии.
    let model = model_source.resolve(&FrameNoiseFacts {
        camera: &facts.stream.camera,
        iso,
        phone_profile: facts.first_phone_profile.as_ref(),
    });
    let mut regions = Vec::new();
    let mut pooling = Vec::new();
    for region in &loaded.regions {
        let (report, pool) = analyze_region(region, loaded, scene, settings, iso, defect_maps, &model)?;
        regions.push(report);
        pooling.push(pool);
    }
    let light_flicker = regions.iter().any(|region| region.light_flicker);
    Ok(SeriesAnalysis {
        report: SeriesReport {
            series_id: loaded.entry.series_id.clone(),
            scene: loaded.entry.scene.clone(),
            camera: loaded.entry.camera.clone(),
            iso,
            iso_in_frames: facts.iso_values.clone(),
            exposure_ns: loaded.entry.exposure_ns,
            exposure_in_frames_ns: facts.exposure_ns,
            frames: facts.frame_count,
            thermal_status: facts.thermal_status.clone(),
            levels: facts.levels,
            profile: ProfileReport::from_series(&facts.profile),
            device: facts.device.clone(),
            measured_on: crate::table_export::civil_date(facts.started_wall_clock_millis),
            light_flicker,
            regions,
        },
        model,
        pooling,
    })
}

/// Анализ одной области.
fn analyze_region(
    region: &RegionFrames,
    loaded: &LoadedSeries,
    scene: SceneKind,
    settings: &AnalysisSettings,
    iso: u32,
    defect_maps: &DefectMaps,
    model_outcome: &NoiseModelOutcome,
) -> Result<(RegionReport, RegionPooling), CalibrationError> {
    let facts = &loaded.facts;
    // Карта дефектов: какие пиксели не брать в корзины (см. модуль `defect_map`).
    let (defect_flags, defect_source) = if settings.exclude_defective_pixels {
        match defect_maps.lookup(
            &loaded.entry.camera,
            iso,
            &loaded.entry.series_id,
            &region.name,
            region.geometry,
        )? {
            Some(found) => (Some(found.flags), found.source),
            None => (None, DefectMapSource::NoMap),
        }
    } else {
        (None, DefectMapSource::Disabled)
    };
    let excluded_defect_pixels = defect_flags.map_or(0, |flags| flags.iter().filter(|flag| **flag).count());
    let levels = &facts.levels;
    let white_level = levels.white.round().clamp(0.0, f64::from(u16::MAX)) as u16;
    let phone_model = match model_outcome {
        NoiseModelOutcome::Ready { model, .. } => Some(model),
        NoiseModelOutcome::Unavailable(_) => None,
    };

    let raw = SplitAccumulators::accumulate(region.geometry, &region.frames, white_level, |_| None);
    let raw_all = raw.all().finish();
    let flicker = analyze_flicker(region, levels, &raw_all, settings);
    let light_flicker = matches!(
        &flicker.assessment,
        FlickerAssessment::Measured(measurement) if measurement.light_flicker
    );

    // Данные подгонки: сырые или с поправкой мерцания (только у помеченных областей).
    let (fit_all, fit_first, fit_second, fit_data, corrected_variance) = match &flicker.correction {
        None => (
            raw_all.clone(),
            raw.first_half.finish(),
            raw.second_half.finish(),
            FitData::Raw,
            None,
        ),
        Some(correction) => {
            let corrected = SplitAccumulators::accumulate(region.geometry, &region.frames, white_level, |frame| {
                Some(FrameCorrection {
                    black: levels.black,
                    row_scale: correction.row_scale_of_frame(frame),
                })
            });
            let mut stats = [
                corrected.all().finish(),
                corrected.first_half.finish(),
                corrected.second_half.finish(),
            ];
            for stat in &mut stats {
                stat.divide_variance_by_position(&correction.variance_bias);
            }
            let variance = QuadPosition::all().map(|p| stats[0].mean_variance_of_position(p));
            let [all, first, second] = stats;
            (all, first, second, FitData::FlickerCorrected, Some(variance))
        }
    };
    // Закрытый объектив — одна тёмная точка (шум чтения нормальных пикселей), ровное поле — корзины по сигналу.
    let mode = match scene {
        SceneKind::ClosedLens | SceneKind::ClosedLensHot => BinningMode::SingleDarkPoint,
        SceneKind::FlatField | SceneKind::Other => BinningMode::SeriesPoint,
    };
    let bins = HalvesBins {
        all: bin_region(&fit_all, levels, settings, phone_model, mode, defect_flags),
        first_half: bin_region(&fit_first, levels, settings, phone_model, mode, defect_flags),
        second_half: bin_region(&fit_second, levels, settings, phone_model, mode, defect_flags),
    };
    let diagnostic_bins = bin_region(
        &fit_all,
        levels,
        settings,
        phone_model,
        BinningMode::BySignal,
        defect_flags,
    );
    // Шумные пиксели считаются по тем же данным, что идут в подгонку (с поправкой мерцания у помеченных серий).
    let noisy_pixels =
        phone_model.and_then(|model| measure_noisy_pixels(&fit_all, levels, model, defect_flags, settings));
    let corner_corrected = (region.role == RegionRole::Corner && scene == SceneKind::FlatField)
        .then(|| bin_corrected_corner(region, &fit_all, facts, levels, phone_model, defect_flags, settings));

    let fixed_pattern = match scene {
        SceneKind::ClosedLens | SceneKind::ClosedLensHot => Some(measure_dsnu(&raw_all, settings)),
        SceneKind::FlatField => Some(measure_prnu(&raw_all, levels, settings)),
        SceneKind::Other => None,
    };
    let (bands, correlations) = measure_bands_and_correlations(region.geometry, &region.frames, &raw_all, settings);
    let dark = scene
        .is_dark()
        .then(|| measure_dark(&raw_all, levels, facts.static_black, facts.dynamic_black, settings));
    let report = RegionReport {
        name: region.name.clone(),
        role: region.role,
        geometry: region.geometry,
        flicker: flicker.assessment,
        light_flicker,
        fit_data,
        variance_effect: VarianceEffect {
            raw_dn2: QuadPosition::all().map(|p| raw_all.mean_variance_of_position(p)),
            flicker_corrected_dn2: corrected_variance,
        },
        saturated_pixels: count_saturated_pixels(&raw_all),
        noisy_pixels,
        defect_map: defect_source,
        excluded_defect_pixels,
        fixed_pattern,
        bands,
        correlations,
        dark,
    };
    Ok((
        report,
        RegionPooling {
            role: region.role,
            bins,
            diagnostic_bins,
            corner_corrected,
            noisy: noisy_pixels,
        },
    ))
}

fn count_saturated_pixels(stats: &TemporalStats) -> usize {
    stats.saturated_samples.iter().filter(|count| **count > 0).count()
}
