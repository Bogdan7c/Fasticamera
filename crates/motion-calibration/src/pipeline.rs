//! Прогон по набору серий: отбор по индексу, параллельный замер серий, сводка.
//! Серии не зависят друг от друга, поэтому рабочие потоки берут их из общей очереди.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

use camera_motion::DeviceMotionProfile;
use noise_calibration::{CalibrationError, SeriesEntry};

use crate::error::{ErrorScope, MeasureError};
use crate::report::{FailedSeries, MotionReport, SeriesReport};
use crate::series_run::{RunOptions, analyze_series};
use crate::settings::MeasureSettings;
use crate::summary::summarize;

/// Какие серии брать.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesFilter {
    /// Подстроки имён сцен (сцена подходит, если содержит любую); пусто — любые.
    pub scene_substrings: Vec<String>,
    /// Точные номера серий; если заданы, берутся именно они (сцены не фильтруют).
    pub series_ids: Vec<String>,
}

/// Отбирает серии из индекса. Номер, которого нет в индексе, — ошибка (опечатку не пропускаем).
pub fn select_entries(entries: &[SeriesEntry], filter: &SeriesFilter) -> Result<Vec<SeriesEntry>, MeasureError> {
    let selected: Vec<SeriesEntry> = if filter.series_ids.is_empty() {
        entries
            .iter()
            .filter(|entry| {
                filter.scene_substrings.is_empty()
                    || filter
                        .scene_substrings
                        .iter()
                        .any(|part| entry.scene.contains(part.as_str()))
            })
            .cloned()
            .collect()
    } else {
        filter
            .series_ids
            .iter()
            .map(|series_id| {
                entries
                    .iter()
                    .find(|entry| &entry.series_id == series_id)
                    .cloned()
                    .ok_or_else(|| CalibrationError::SeriesNotInIndex {
                        series_id: series_id.clone(),
                    })
            })
            .collect::<Result<_, _>>()?
    };
    if selected.is_empty() {
        return Err(CalibrationError::NothingSelected.into());
    }
    Ok(selected)
}

/// Меряет все серии `entries` в `jobs` потоках; порядок отчёта — порядок `entries`.
///
/// Ошибка одной серии (битый кадр, непригодная область) серию помечает «не посчитана» с причиной, а
/// прогон продолжается: остальные серии в отчёте. Прогон прерывают только ошибки уровня прогона
/// ([`ErrorScope::WholeRun`]: камеры нет в профиле, настройки модуля, упавший поток).
pub fn analyze_entries(
    series_root: &Path,
    entries: &[SeriesEntry],
    profile: &DeviceMotionProfile,
    settings: &MeasureSettings,
    options: RunOptions,
    jobs: usize,
) -> Result<MotionReport, MeasureError> {
    let started = Instant::now();
    let slots = measure_in_parallel(entries, jobs, |entry| {
        analyze_series(series_root, entry, profile, settings, options)
    })?;
    let mut series = Vec::with_capacity(entries.len());
    let mut failed_series = Vec::new();
    for (entry, slot) in entries.iter().zip(slots) {
        match slot {
            Some(Ok(report)) => series.push(report),
            Some(Err(error)) => match error.scope() {
                ErrorScope::WholeRun => return Err(error),
                ErrorScope::OneSeries => failed_series.push(FailedSeries {
                    series_id: entry.series_id.clone(),
                    scene: entry.scene.clone(),
                    camera: entry.camera.clone(),
                    reason: error.to_string(),
                }),
            },
            None => {
                return Err(MeasureError::Unusable {
                    series_id: entry.series_id.clone(),
                    reason: "результат серии не получен".to_owned(),
                });
            }
        }
    }
    Ok(MotionReport {
        summary: summarize(&series),
        series,
        failed_series,
        elapsed_seconds: Some(started.elapsed().as_secs_f64()),
    })
}

/// Исход одной серии в общей таблице результатов (`None` — поток до неё не дошёл).
type SeriesSlot = Option<Result<SeriesReport, MeasureError>>;

/// Раздаёт серии `jobs` потокам из общей очереди и собирает исходы по местам. Дожидается ВСЕХ потоков,
/// даже если какой-то упал: иначе второй упавший поток уронил бы весь `thread::scope` паникой, а не
/// вернулся бы ошибкой `WorkerPanicked`.
fn measure_in_parallel<F>(entries: &[SeriesEntry], jobs: usize, measure: F) -> Result<Vec<SeriesSlot>, MeasureError>
where
    F: Fn(&SeriesEntry) -> Result<SeriesReport, MeasureError> + Sync,
{
    let next_entry = AtomicUsize::new(0);
    let results: Mutex<Vec<SeriesSlot>> = Mutex::new((0..entries.len()).map(|_| None).collect());
    let first_panic = thread::scope(|scope| {
        let workers: Vec<_> = (0..jobs.max(1).min(entries.len()))
            .map(|_| {
                scope.spawn(|| {
                    loop {
                        let position = next_entry.fetch_add(1, Ordering::Relaxed);
                        let Some(entry) = entries.get(position) else {
                            break;
                        };
                        let outcome = measure(entry);
                        // Отравленный замок означает, что другой поток уже упал: его паника вернётся из join.
                        if let Ok(mut slots) = results.lock() {
                            slots[position] = Some(outcome);
                        }
                    }
                })
            })
            .collect();
        // Join каждого потока: первая паника запоминается, остальные тоже забираются (не всплывают из scope).
        let mut first_panic: Option<String> = None;
        for worker in workers {
            if let Err(panic) = worker.join() {
                first_panic.get_or_insert_with(|| panic_message(&panic));
            }
        }
        first_panic
    });
    if let Some(message) = first_panic {
        return Err(MeasureError::WorkerPanicked { message });
    }
    results.into_inner().map_err(|_| MeasureError::WorkerPanicked {
        message: "замок результатов отравлен".to_owned(),
    })
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "причина неизвестна".to_owned())
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod pipeline_tests;
