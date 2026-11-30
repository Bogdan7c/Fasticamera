//! Конвейер замера: серии из индекса загружаются и анализируются параллельно, результаты собираются в отчёт.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::aggregate::build_report;
use crate::analysis::{SeriesAnalysis, analyze_series};
use crate::defect_map::DefectMaps;
use crate::error::CalibrationError;
use crate::index::{SceneKind, SeriesEntry};
use crate::loader::load_series;
use crate::report::{ReferenceModelKind, Report};
use crate::settings::AnalysisSettings;
use noise_model::{NoiseModelSource, ProfilePlausibility};

/// Загружает и анализирует серию (кадры живут только на время анализа).
fn process_entry(
    series_root: &Path,
    entry: &SeriesEntry,
    settings: &AnalysisSettings,
    defect_maps: &DefectMaps,
    model_source: &NoiseModelSource,
) -> Result<SeriesAnalysis, CalibrationError> {
    let loaded = load_series(series_root, entry, settings)?;
    analyze_series(&loaded, settings, defect_maps, model_source)
}

/// ISO серии закрытого объектива: индекс, а при `auto` — из кадров.
fn dark_series_iso(entry: &SeriesEntry, loaded: &crate::loader::LoadedSeries) -> Option<u32> {
    entry.iso.or_else(|| loaded.facts.iso_values.first().copied())
}

/// Первый проход: карты дефектов по сериям закрытого объектива (кадры серии живут только на время прохода).
fn build_defect_maps(
    series_root: &Path,
    entries: &[SeriesEntry],
    settings: &AnalysisSettings,
) -> Result<DefectMaps, CalibrationError> {
    let mut maps = DefectMaps::default();
    if !settings.exclude_defective_pixels {
        return Ok(maps);
    }
    for entry in entries
        .iter()
        .filter(|entry| entry.scene_kind() == SceneKind::ClosedLens)
    {
        let loaded = load_series(series_root, entry, settings)?;
        if let Some(iso) = dark_series_iso(entry, &loaded) {
            maps.add_dark_series(&loaded, iso, settings);
        }
    }
    Ok(maps)
}

/// Замер по набору серий: параллельно по сериям (число потоков — из настроек), отчёт — по порядку индекса.
/// Первая ошибка прерывает замер: частичный отчёт, где серия молча пропущена, хуже отсутствия отчёта.
pub fn analyze_entries(
    series_root: &Path,
    entries: &[SeriesEntry],
    settings: &AnalysisSettings,
) -> Result<Report, CalibrationError> {
    let source = NoiseModelSource::PhoneProfile(ProfilePlausibility::default());
    analyze_entries_against(
        series_root,
        entries,
        settings,
        &source,
        ReferenceModelKind::PhoneProfile,
    )
}

/// То же с выбором эталонной модели ворот: профиль телефона или таблица устройства (`reference` описывает её в отчёте).
pub fn analyze_entries_against(
    series_root: &Path,
    entries: &[SeriesEntry],
    settings: &AnalysisSettings,
    model_source: &NoiseModelSource,
    reference: ReferenceModelKind,
) -> Result<Report, CalibrationError> {
    let defect_maps = build_defect_maps(series_root, entries, settings)?;
    let next_entry = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<SeriesAnalysis, CalibrationError>>>> =
        Mutex::new((0..entries.len()).map(|_| None).collect());
    let workers = settings.worker_threads.get().min(entries.len().max(1));
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    loop {
                        let position = next_entry.fetch_add(1, Ordering::Relaxed);
                        let Some(entry) = entries.get(position) else { break };
                        let outcome = process_entry(series_root, entry, settings, &defect_maps, model_source);
                        let failed = outcome.is_err();
                        if let Ok(mut slots) = results.lock() {
                            slots[position] = Some(outcome);
                        }
                        if failed {
                            // Остальные серии не нужны: отчёт всё равно не соберётся.
                            next_entry.store(entries.len(), Ordering::Relaxed);
                            break;
                        }
                    }
                })
            })
            .collect();
        handles.into_iter().try_for_each(|handle| {
            handle.join().map_err(|payload| CalibrationError::WorkerPanicked {
                message: payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "причина неизвестна".to_owned()),
            })
        })
    })?;
    let slots = results.into_inner().map_err(|_| CalibrationError::WorkerPanicked {
        message: "замок результатов отравлен".to_owned(),
    })?;
    let mut analyses = Vec::with_capacity(entries.len());
    for slot in slots {
        match slot {
            Some(Ok(analysis)) => analyses.push(analysis),
            Some(Err(error)) => return Err(error),
            // Слот пуст только после аварийной остановки на ошибке другого потока: её вернёт соседний слот.
            None => {}
        }
    }
    Ok(build_report(&analyses, settings, reference))
}
