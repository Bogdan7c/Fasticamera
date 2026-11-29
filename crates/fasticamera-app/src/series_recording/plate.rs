//! Текст плашки статуса записи (решение DN21): ЧИСТЫЕ функции «состояние рекордера → подсказка оператору».
//! Форматирование здесь отдельно от логики показа (`plate_presenter`) и от рекордера.
//!
//! Тексты русские, числа с десятичной запятой, объём — в десятичных гигабайтах (как показывает Android).

use raw_series::{InterruptionCause, SeriesOutcome};
use raw_series_recorder::{
    BeginOutcome, LastSeries, RecorderStatus, RecordingProgress, SeriesResult, SeriesTarget, UnavailableReason,
};
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptKind};

/// Байт в «гигабайте» плашки (десятичном).
const BYTES_PER_GIGABYTE: f64 = 1_000_000_000.0;

/// Число с одним знаком после запятой и десятичной запятой: `1,4`.
fn decimal(value: f64) -> String {
    format!("{value:.1}").replace('.', ",")
}

/// Объём в гигабайтах: `41,2 ГБ`.
pub fn gigabytes(bytes: u64) -> String {
    format!("{} ГБ", decimal(bytes as f64 / BYTES_PER_GIGABYTE))
}

/// Свободное место для текста: неизвестное названо словами, а не выдумано нулём.
fn free_space_text(free_bytes: Option<u64>) -> String {
    match free_bytes {
        Some(bytes) => format!("свободно {}", gigabytes(bytes)),
        None => "свободное место неизвестно".to_owned(),
    }
}

/// Плашка по состоянию рекордера. `free_bytes` — свободное место сейчас (`None` — узнать не удалось).
pub fn plate_for(status: &RecorderStatus, free_bytes: Option<u64>) -> OperatorPrompt {
    match status {
        RecorderStatus::AwaitingFirstFrame => {
            OperatorPrompt::new(OperatorPromptKind::Prepare, "REC · ждём кадр камеры", "")
        }
        RecorderStatus::Recording(progress) => recording_plate(progress),
        RecorderStatus::Idle { last: None } => OperatorPrompt::new(
            OperatorPromptKind::Info,
            format!("REC готов · {}", free_space_text(free_bytes)),
            "серий в этом запуске ещё не было",
        ),
        RecorderStatus::Idle { last: Some(last) } => idle_plate(last, free_bytes),
    }
}

fn recording_plate(progress: &RecordingProgress) -> OperatorPrompt {
    let skipped = progress.frames_skipped;
    let detail = match progress.target {
        SeriesTarget::ByDuration(length) => format!(
            "{} кадров · пропусков {skipped} · {} / {} с",
            progress.frames_written,
            decimal(progress.elapsed.as_secs_f64()),
            decimal(length.as_secs_f64()),
        ),
        SeriesTarget::ByFrames(count) => format!(
            "{} из {count} кадров · пропусков {skipped}",
            progress.frames_written + skipped
        ),
    };
    OperatorPrompt::new(OperatorPromptKind::Act, "REC · идёт запись", detail)
}

fn idle_plate(last: &LastSeries, free_bytes: Option<u64>) -> OperatorPrompt {
    let (frames, skipped, verdict, good) = last_series_facts(last);
    let mut detail = format!(
        "последняя {}: {frames} кадров, пропусков {skipped}, {verdict}",
        last.series_id.0
    );
    if last.camera_dropped_frames > 0 {
        detail.push_str(&format!(", потерь камеры {}", last.camera_dropped_frames));
    }
    let kind = if good {
        OperatorPromptKind::Done
    } else {
        OperatorPromptKind::Act
    };
    OperatorPrompt::new(kind, format!("REC готов · {}", free_space_text(free_bytes)), detail)
}

/// Кадры, пропуски, вердикт словами и «годна ли» (по итогу серии; полную проверку CRC делает `raw-series-check`).
fn last_series_facts(last: &LastSeries) -> (u64, u64, String, bool) {
    match &last.result {
        SeriesResult::CloseFailed { message } => {
            (0, 0, format!("ошибка записи: манифест не закрыт ({message})"), false)
        }
        SeriesResult::Closed(summary) => {
            let frames = summary.counters.written;
            let skipped = summary.counters.skipped_total();
            let (verdict, good) = outcome_words(&summary.outcome, frames);
            (frames, skipped, verdict, good)
        }
    }
}

/// Исход серии словами и признак «годна» (завершена и есть кадры).
pub fn outcome_words(outcome: &SeriesOutcome, frames_written: u64) -> (String, bool) {
    match outcome {
        SeriesOutcome::Completed | SeriesOutcome::CompletedWithSkips => ("годна".to_owned(), frames_written > 0),
        SeriesOutcome::OutOfSpace => ("не хватило места".to_owned(), false),
        SeriesOutcome::CameraInterrupted { cause } => (format!("оборвана: {}", interruption_words(cause)), false),
        SeriesOutcome::WriteFailed { message } => (format!("ошибка записи: {message}"), false),
        SeriesOutcome::Cancelled => ("отменена".to_owned(), false),
        SeriesOutcome::InProgress => ("не закрыта".to_owned(), false),
    }
}

fn interruption_words(cause: &InterruptionCause) -> String {
    match cause {
        InterruptionCause::CameraSwitched => "смена камеры".to_owned(),
        InterruptionCause::StreamRestarted => "перезапуск потока".to_owned(),
        InterruptionCause::CameraDisconnected => "камера отключена".to_owned(),
        InterruptionCause::Other { message } => message.clone(),
    }
}

/// Причина отказа начать серию словами (плашка, отчёт сценария).
pub fn describe_refusal(outcome: &BeginOutcome) -> String {
    match outcome {
        BeginOutcome::Started(_) => "серия началась".to_owned(),
        BeginOutcome::Busy => "рекордер занят предыдущей серией".to_owned(),
        BeginOutcome::NotEnoughSpace {
            free_bytes,
            needed_bytes,
        } => format!(
            "не хватило места: свободно {}, нужно {}",
            gigabytes(*free_bytes),
            gigabytes(*needed_bytes)
        ),
        BeginOutcome::Unavailable(reason) => describe_unavailable(reason),
    }
}

fn describe_unavailable(reason: &UnavailableReason) -> String {
    match reason {
        UnavailableReason::InvalidRequest(message) => format!("запрос не годится: {message}"),
        UnavailableReason::RecorderStopped => "рекордер остановлен".to_owned(),
        UnavailableReason::StorageUnknown(message) => format!("накопитель: {message}"),
        UnavailableReason::NoFrameArrived { waited } => {
            format!("камера не дала кадр за {} с", decimal(waited.as_secs_f64()))
        }
        UnavailableReason::StreamInterrupted(cause) => format!("поток камеры прерван: {cause:?}"),
        UnavailableReason::ReceivingStopped => "приём кадров выключили".to_owned(),
        UnavailableReason::BufferUnreadable(message) => format!("буфер кадра не читается: {message}"),
        UnavailableReason::RegionsRejected(message) => format!("области кадра: {message}"),
        UnavailableReason::StorageFailed(message) => format!("ошибка записи: {message}"),
        UnavailableReason::Cancelled => "отменена до первого кадра".to_owned(),
    }
}

/// Плашка отказа начать серию.
pub fn refusal_plate(outcome: &BeginOutcome) -> OperatorPrompt {
    OperatorPrompt::new(
        OperatorPromptKind::Act,
        "REC · серия не началась",
        describe_refusal(outcome),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use raw_series::{GyroSummary, SeriesCounters, SeriesId, SeriesSummary, SkipReason};
    use raw_series_recorder::GyroTailState;

    use super::*;

    fn closed(outcome: SeriesOutcome, written: u64, skipped: u64, camera_dropped: u64) -> RecorderStatus {
        let skipped_map = if skipped > 0 {
            BTreeMap::from([(SkipReason::QueueOverflow, skipped)])
        } else {
            BTreeMap::new()
        };
        RecorderStatus::Idle {
            last: Some(LastSeries {
                series_id: SeriesId("20261129-183012_cam2".to_owned()),
                directory: PathBuf::from("/x"),
                result: SeriesResult::Closed(SeriesSummary {
                    series_id: SeriesId("20261129-183012_cam2".to_owned()),
                    outcome,
                    counters: SeriesCounters {
                        written,
                        skipped: skipped_map,
                        interruptions: 0,
                        camera_dropped_frames: camera_dropped,
                    },
                    gyro: GyroSummary::default(),
                    frames_bytes_written: 0,
                    frames_io: Box::default(),
                }),
                free_space_bytes_after: None,
                camera_dropped_frames: camera_dropped,
                gyro_tail: GyroTailState::Covered,
            }),
        }
    }

    fn text(prompt: &OperatorPrompt) -> String {
        format!("{} · {}", prompt.headline(), prompt.detail())
    }

    #[test]
    fn recording_plate_shows_frames_skips_and_seconds_with_decimal_comma() {
        let status = RecorderStatus::Recording(RecordingProgress {
            series_id: SeriesId("s".to_owned()),
            frames_written: 87,
            frames_skipped: 0,
            elapsed: Duration::from_millis(1_400),
            target: SeriesTarget::ByDuration(Duration::from_secs(3)),
        });
        let prompt = plate_for(&status, Some(1));
        assert_eq!(prompt.kind(), OperatorPromptKind::Act);
        assert_eq!(prompt.headline(), "REC · идёт запись");
        assert_eq!(prompt.detail(), "87 кадров · пропусков 0 · 1,4 / 3,0 с");
    }

    #[test]
    fn idle_plate_without_series_shows_free_space() {
        let prompt = plate_for(&RecorderStatus::Idle { last: None }, Some(41_200_000_000));
        assert_eq!(prompt.headline(), "REC готов · свободно 41,2 ГБ");
        let unknown = plate_for(&RecorderStatus::Idle { last: None }, None);
        assert!(unknown.headline().contains("неизвестно"), "{}", text(&unknown));
    }

    #[test]
    fn good_series_is_reported_as_usable_and_counts_camera_losses() {
        let prompt = plate_for(&closed(SeriesOutcome::Completed, 180, 0, 0), Some(41_200_000_000));
        assert_eq!(prompt.kind(), OperatorPromptKind::Done);
        assert_eq!(
            text(&prompt),
            "REC готов · свободно 41,2 ГБ · последняя 20261129-183012_cam2: 180 кадров, пропусков 0, годна"
        );
        let lossy = plate_for(
            &closed(SeriesOutcome::CompletedWithSkips, 170, 10, 3),
            Some(1_000_000_000),
        );
        assert!(
            lossy
                .detail()
                .contains("170 кадров, пропусков 10, годна, потерь камеры 3"),
            "{}",
            text(&lossy)
        );
    }

    #[test]
    fn every_failure_outcome_is_named_in_words_and_is_not_usable() {
        let cases = [
            (
                SeriesOutcome::CameraInterrupted {
                    cause: InterruptionCause::CameraSwitched,
                },
                "оборвана: смена камеры",
            ),
            (SeriesOutcome::OutOfSpace, "не хватило места"),
            (
                SeriesOutcome::WriteFailed {
                    message: "диск".to_owned(),
                },
                "ошибка записи: диск",
            ),
            (SeriesOutcome::Cancelled, "отменена"),
        ];
        for (outcome, words) in cases {
            let prompt = plate_for(&closed(outcome, 10, 0, 0), None);
            assert!(prompt.detail().ends_with(words), "{}", text(&prompt));
            assert_eq!(prompt.kind(), OperatorPromptKind::Act, "{}", text(&prompt));
        }
        assert!(
            !outcome_words(&SeriesOutcome::Completed, 0).1,
            "без кадров серия не годна"
        );
    }

    #[test]
    fn refusals_are_named_with_numbers() {
        let space = describe_refusal(&BeginOutcome::NotEnoughSpace {
            free_bytes: 300_000_000,
            needed_bytes: 2_900_000_000,
        });
        assert_eq!(space, "не хватило места: свободно 0,3 ГБ, нужно 2,9 ГБ");
        assert!(describe_refusal(&BeginOutcome::Busy).contains("занят"));
        let silent = describe_refusal(&BeginOutcome::Unavailable(UnavailableReason::NoFrameArrived {
            waited: Duration::from_secs(2),
        }));
        assert_eq!(silent, "камера не дала кадр за 2,0 с");
        assert_eq!(refusal_plate(&BeginOutcome::Busy).headline(), "REC · серия не началась");
    }
}
