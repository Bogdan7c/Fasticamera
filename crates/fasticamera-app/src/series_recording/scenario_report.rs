//! Отчёт и вердикт сценария `raw-series`: чистые функции над итогом серии. Ввода-вывода нет, кроме чтения журнала
//! кадров серии с диска ([`read_timing`]), чтобы посчитать длительность и частоту по меткам СЕНСОРА.

use std::collections::BTreeMap;
use std::path::Path;

use raw_series::{CameraLostFrames, SeriesReader};
use raw_series_recorder::{LastSeries, SeriesResult};
use serde::Serialize;

use super::plate::outcome_words;

/// Длительность и частота серии по меткам сенсора записанных кадров.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SeriesTiming {
    /// От метки первого записанного кадра до метки последнего, мс.
    pub span_ms: f64,
    /// Кадров в секунду по меткам: `(кадров − 1) / span`; `None`, если кадр один или метки совпали.
    pub frames_per_second: Option<f64>,
}

/// Считает тайминг по меткам времени кадров (чистая арифметика).
pub fn timing_of(timestamps_nanos: &[i64]) -> Option<SeriesTiming> {
    let (first, last) = (timestamps_nanos.first()?, timestamps_nanos.last()?);
    let span_nanos = last.saturating_sub(*first);
    let frames_per_second = (timestamps_nanos.len() > 1 && span_nanos > 0)
        .then(|| (timestamps_nanos.len() - 1) as f64 / (span_nanos as f64 / 1e9));
    Some(SeriesTiming {
        span_ms: span_nanos as f64 / 1e6,
        frames_per_second,
    })
}

/// Читает метки кадров из журнала серии. Ошибка чтения — текстом (отчёт скажет, что тайминга нет).
pub fn read_timing(directory: &Path) -> Result<Option<SeriesTiming>, String> {
    let reader = SeriesReader::open(directory).map_err(|error| error.to_string())?;
    let stamps: Vec<i64> = reader
        .written_frames()
        .iter()
        .map(|frame| frame.sensor_timestamp.as_nanos())
        .collect();
    Ok(timing_of(&stamps))
}

/// Что сценарий сообщает о серии.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeriesReport {
    pub series_id: String,
    /// Каталог серии на накопителе (забирается `adb pull`).
    pub directory: String,
    /// Исход серии словами.
    pub outcome: String,
    pub frames_written: u64,
    pub frames_skipped: u64,
    /// Пропуски по причинам (имена причин из формата серии).
    pub skipped_by_reason: BTreeMap<String, u64>,
    /// Сколько раз за серию reader камеры упёрся в предел пула (кадры задержаны, но записаны).
    pub reader_pool_exhaustions: u64,
    /// Потери камеры за серию — кадры, которых в журнале серии нет вовсе (дыры в метках сенсора).
    /// В JSON: `{"counted": N}`; `"not_counted"` — счёт недоступен.
    pub camera_lost_frames: CameraLostFrames,
    pub timing: Option<SeriesTiming>,
    /// Почему тайминга нет (журнал серии не прочитан).
    pub timing_error: Option<String>,
    /// Серия годна по итогу: завершена и в ней есть кадры.
    pub usable: bool,
}

/// Отчёт по итогу серии рекордера и прочитанному тайминге.
pub fn series_report(last: &LastSeries, timing: Result<Option<SeriesTiming>, String>) -> SeriesReport {
    let (timing, timing_error) = match timing {
        Ok(timing) => (timing, None),
        Err(error) => (None, Some(error)),
    };
    let base = |outcome: String, written, skipped, by_reason, usable| SeriesReport {
        series_id: last.series_id.0.clone(),
        directory: last.directory.display().to_string(),
        outcome,
        frames_written: written,
        frames_skipped: skipped,
        skipped_by_reason: by_reason,
        reader_pool_exhaustions: last.reader_pool_exhaustions,
        camera_lost_frames: last.camera_lost_frames,
        timing,
        timing_error,
        usable,
    };
    match &last.result {
        SeriesResult::CloseFailed { message } => base(
            format!("ошибка записи: манифест не закрыт ({message})"),
            0,
            0,
            BTreeMap::new(),
            false,
        ),
        SeriesResult::Closed(summary) => {
            let (words, usable) = outcome_words(&summary.outcome, summary.counters.written);
            let by_reason = summary
                .counters
                .skipped
                .iter()
                .map(|(reason, count)| (format!("{reason:?}"), *count))
                .collect();
            base(
                words,
                summary.counters.written,
                summary.counters.skipped_total(),
                by_reason,
                usable,
            )
        }
    }
}

/// Нарушения вердикта: серия обязана быть годной.
pub fn violations_of(report: &SeriesReport) -> Vec<String> {
    let mut violations = Vec::new();
    if !report.usable {
        violations.push(format!("серия {} не годна: {}", report.series_id, report.outcome));
    }
    if report.frames_written == 0 {
        violations.push(format!("серия {} без записанных кадров", report.series_id));
    }
    violations
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use raw_series::{GyroSummary, SeriesCounters, SeriesId, SeriesOutcome, SeriesSummary, SkipReason};
    use raw_series_recorder::GyroTailState;

    use super::*;

    fn last_of(outcome: SeriesOutcome, written: u64, overflow: u64) -> LastSeries {
        LastSeries {
            series_id: SeriesId("20261129-183012_cam2".to_owned()),
            directory: PathBuf::from("/data/raw-series/20261129-183012_cam2"),
            result: SeriesResult::Closed(Box::new(SeriesSummary {
                series_id: SeriesId("20261129-183012_cam2".to_owned()),
                outcome,
                counters: SeriesCounters {
                    written,
                    skipped: if overflow > 0 {
                        BTreeMap::from([(SkipReason::QueueOverflow, overflow)])
                    } else {
                        BTreeMap::new()
                    },
                    interruptions: 0,
                    reader_pool_exhaustions: 1,
                    camera_lost_frames: CameraLostFrames::Counted(2),
                },
                gyro: GyroSummary::default(),
                frames_bytes_written: 0,
                frames_io: Box::default(),
            })),
            free_space_bytes_after: None,
            reader_pool_exhaustions: 1,
            camera_lost_frames: CameraLostFrames::Counted(2),
            gyro_tail: GyroTailState::Covered,
        }
    }

    #[test]
    fn timing_counts_frames_per_second_by_sensor_marks() {
        // 61 кадр с шагом 16,666667 мс = 1 секунда сцены → 60 к/с.
        let stamps: Vec<i64> = (0..61).map(|index| 1_000_000_000 + index * 16_666_667).collect();
        let timing = timing_of(&stamps).expect("метки есть");
        assert!((timing.span_ms - 1_000.0).abs() < 0.1, "{timing:?}");
        assert!(
            (timing.frames_per_second.expect("к/с") - 60.0).abs() < 0.01,
            "{timing:?}"
        );
        assert_eq!(timing_of(&[5]).expect("один кадр").frames_per_second, None);
        assert_eq!(timing_of(&[]), None);
    }

    #[test]
    fn report_of_a_good_series_names_counts_losses_and_is_usable() {
        let report = series_report(&last_of(SeriesOutcome::CompletedWithSkips, 170, 10), Ok(None));
        assert_eq!(report.series_id, "20261129-183012_cam2");
        assert_eq!((report.frames_written, report.frames_skipped), (170, 10));
        assert_eq!(report.skipped_by_reason.get("QueueOverflow"), Some(&10));
        assert_eq!(report.reader_pool_exhaustions, 1);
        assert_eq!(report.camera_lost_frames, CameraLostFrames::Counted(2));
        // В JSON отчёта smoke оба числа под своими ключами, потери — «посчитано, N».
        let json = serde_json::to_value(&report).expect("отчёт в JSON");
        assert_eq!(json["reader_pool_exhaustions"], 1);
        assert_eq!(json["camera_lost_frames"], serde_json::json!({ "counted": 2 }));
        assert!(report.usable);
        assert!(violations_of(&report).is_empty());
    }

    #[test]
    fn interrupted_or_empty_series_is_a_violation_with_the_reason() {
        let interrupted = series_report(
            &last_of(
                SeriesOutcome::CameraInterrupted {
                    cause: raw_series::InterruptionCause::CameraSwitched,
                },
                30,
                0,
            ),
            Err("журнал не читается".to_owned()),
        );
        assert_eq!(interrupted.outcome, "оборвана: смена камеры");
        assert_eq!(interrupted.timing_error.as_deref(), Some("журнал не читается"));
        assert!(violations_of(&interrupted).iter().any(|text| text.contains("оборвана")));
        let empty = series_report(&last_of(SeriesOutcome::Completed, 0, 0), Ok(None));
        assert!(
            violations_of(&empty)
                .iter()
                .any(|text| text.contains("без записанных кадров"))
        );
    }
}
