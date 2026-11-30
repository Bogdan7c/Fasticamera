//! Проверка серии: `verify(dir)` читает всё, что записано, и отвечает «годна ли серия».
//!
//! Серия **годна** ([`VerifyReport::is_usable`]), когда одновременно:
//! * она закрыта итогом «завершена» или «завершена с пропусками» (не оборвана, не отменена);
//! * записан хотя бы один кадр;
//! * у каждого кадра сошлась CRC и хватает байт в `frames.bin`;
//! * каждая потеря названа: номера кадров потока без дыр, а дыры — пропусками с причиной
//!   (дыры МЕЖДУ записанными кадрами закрываются только пропусками; кадры, выброшенные при
//!   прерывании, лежали в очереди ПОСЛЕ последнего записанного кадра и учитываются отдельно:
//!   [`SequenceLossReport::discarded_at_interruptions`]);
//! * счётчики манифеста сходятся с журналом.
//!
//! Дыры во времени между кадрами и покрытие гироскопом — **предупреждения**: их видно в отчёте,
//! но годность они не отнимают (пропуски и так названы, а гироскопа на устройстве может не быть).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use camera_contract::sensor_cadence;
use serde::Serialize;
use shell_contract::clock::BoottimeNanos;

use crate::error::SeriesReadError;
use crate::events::FrameIndex;
use crate::gyro::{GyroCoverage, GyroPolicy};
use crate::manifest::{CameraLostFrames, SeriesId, SeriesOutcome, SkipReason};
use crate::reader::{ReaderWarning, SeriesCompletion, SeriesReader};

/// Сколько номеров потерянных кадров показывать в отчёте (число потерь считается полностью).
const MAX_LISTED_UNNAMED_SEQUENCES: usize = 50;

/// Закрытие серии в отчёте.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum CompletionReport {
    Finished {
        outcome: SeriesOutcome,
    },
    /// Итога нет: запись оборвана.
    AbandonedWithoutOutcome,
}

/// Дыра во времени между соседними записанными кадрами.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TimestampGap {
    /// Дыра сразу после этого кадра.
    pub after_frame: FrameIndex,
    pub interval_nanos: u64,
    /// Сколько кадров уместилось в дыру — то же правило, что у потока кадров на лету
    /// (`camera_contract::sensor_cadence::frames_missing_in_interval`), всегда ≥ 1.
    pub missing_frames: u64,
}

/// Непрерывность меток времени.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimestampReport {
    pub median_interval_nanos: Option<u64>,
    /// Самый длинный интервал, который ещё не дыра (1,5 медианы без усечения, см. `sensor_cadence`).
    pub gap_threshold_nanos: Option<u64>,
    pub gaps: Vec<TimestampGap>,
}

/// Учёт потерь по номерам кадров потока.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SequenceLossReport {
    /// Сколько номеров в дырах закрыто событиями `skipped`.
    pub named: u64,
    /// Сколько номеров в дырах между записанными кадрами НЕ названы пропусками.
    pub unnamed_total: u64,
    /// Сколько кадров выброшено при прерываниях потока (названный хвост серии; в дыры между
    /// записанными кадрами НЕ входит и их не закрывает).
    pub discarded_at_interruptions: u64,
    /// Первые номера неназванных потерь.
    pub unnamed_listed: Vec<u64>,
}

/// Гироскоп на интервале серии.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct GyroReport {
    pub from: BoottimeNanos,
    pub to: BoottimeNanos,
    pub coverage: GyroCoverage,
    pub samples_in_interval: u64,
}

/// Что делает серию негодной.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "problem")]
pub enum VerifyProblem {
    AbandonedWithoutOutcome,
    OutcomeNotSuccessful {
        outcome: SeriesOutcome,
    },
    NoFramesWritten,
    CrcMismatch {
        frame: FrameIndex,
    },
    FrameTruncated {
        frame: FrameIndex,
    },
    /// Файл `frames.bin` короче, чем записей-шагов по журналу: у последнего кадра обрезана добивка
    /// (полезные байты могут быть целы). Если обрезаны сами байты кадра, это `FrameTruncated`.
    FramesFileShorterThanRecords {
        expected_bytes: u64,
        actual_bytes: u64,
    },
    UnnamedFrameLoss {
        count: u64,
    },
    CountersDisagree {
        detail: String,
    },
}

/// Что стоит знать, но годность не отнимает.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "warning")]
pub enum VerifyWarning {
    TimestampGaps {
        count: u64,
    },
    GyroNotCovering,
    /// В `frames.bin` есть байты после последнего записанного кадра (оборванный кадр).
    TrailingBytesInFrames {
        bytes: u64,
    },
    /// Reader камеры упирался в предел пула (`maxImages`): кадры не потеряны, а задержаны, но пул впритык.
    ReaderPoolExhausted {
        count: u64,
    },
    /// Камера потеряла кадры до потока (дыры в метках сенсора, посчитанные на лету): номера потока
    /// они не получали, в журнале не названы. Те же дыры обычно видны и как `TimestampGaps`.
    CameraLostFrames {
        frames: u64,
    },
    /// У оборванной серии отброшена последняя незавершённая строка файла (процесс убит посреди записи).
    UnfinishedLastLineDropped {
        file: &'static str,
        line: u64,
        bytes: u64,
    },
}

/// Отчёт о проверке серии.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VerifyReport {
    pub series_id: SeriesId,
    pub completion: CompletionReport,
    pub frames_written: u64,
    pub skipped: BTreeMap<SkipReason, u64>,
    pub interruptions: u64,
    /// Исчерпаний пула reader-а за серию (из счётчиков манифеста); больше нуля — ещё и предупреждение.
    pub reader_pool_exhaustions: u64,
    /// Потери камеры за серию (из счётчиков манифеста): у старых серий — «не считалось», а не ноль;
    /// посчитанные больше нуля — ещё и предупреждение.
    pub camera_lost_frames: CameraLostFrames,
    pub timestamps: TimestampReport,
    pub sequence_losses: SequenceLossReport,
    /// `None`, если кадров нет и интервала нет.
    pub gyro: Option<GyroReport>,
    pub problems: Vec<VerifyProblem>,
    pub warnings: Vec<VerifyWarning>,
}

impl VerifyReport {
    /// Годна ли серия (см. описание модуля).
    pub fn is_usable(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Проверяет серию. `Err` — серия не читается вообще (нет манифеста, битый журнал); найденные
/// в читаемой серии нарушения идут в [`VerifyReport::problems`].
pub fn verify(directory: &Path) -> Result<VerifyReport, SeriesReadError> {
    verify_with_policy(directory, GyroPolicy::default())
}

/// То же с заданным допуском гироскопа.
pub fn verify_with_policy(directory: &Path, gyro_policy: GyroPolicy) -> Result<VerifyReport, SeriesReadError> {
    let mut reader = SeriesReader::open(directory)?;
    let mut problems = Vec::new();
    let mut warnings = Vec::new();

    let completion = check_completion(&reader, &mut problems);
    let frames_written = reader.written_frames().len() as u64;
    if frames_written == 0 {
        problems.push(VerifyProblem::NoFramesWritten);
    }
    check_frame_bytes(&mut reader, &mut problems)?;
    let timestamps = check_timestamps(&reader);
    if !timestamps.gaps.is_empty() {
        warnings.push(VerifyWarning::TimestampGaps {
            count: timestamps.gaps.len() as u64,
        });
    }
    let sequence_losses = check_sequence_losses(&reader);
    if sequence_losses.unnamed_total > 0 {
        problems.push(VerifyProblem::UnnamedFrameLoss {
            count: sequence_losses.unnamed_total,
        });
    }
    let skipped = count_skips(&reader);
    check_counters(&reader, &skipped, &mut problems);
    check_frames_file_length(&reader, &mut problems, &mut warnings)?;
    let (reader_pool_exhaustions, camera_lost_frames) = check_stream_losses(&reader, &mut warnings);
    let gyro = check_gyro(&mut reader, gyro_policy, &mut warnings)?;
    // Гироскоп читается лениво, поэтому предупреждения читателя собираем после него.
    warnings.extend(reader.warnings().iter().map(|warning| match warning {
        ReaderWarning::UnfinishedLastLineDropped { file, line, bytes } => VerifyWarning::UnfinishedLastLineDropped {
            file,
            line: *line,
            bytes: *bytes,
        },
    }));

    Ok(VerifyReport {
        series_id: reader.manifest().series_id.clone(),
        completion,
        frames_written,
        skipped,
        interruptions: reader.interruptions().len() as u64,
        reader_pool_exhaustions,
        camera_lost_frames,
        timestamps,
        sequence_losses,
        gyro,
        problems,
        warnings,
    })
}

fn check_completion(reader: &SeriesReader, problems: &mut Vec<VerifyProblem>) -> CompletionReport {
    match reader.completion() {
        SeriesCompletion::AbandonedWithoutOutcome => {
            problems.push(VerifyProblem::AbandonedWithoutOutcome);
            CompletionReport::AbandonedWithoutOutcome
        }
        SeriesCompletion::Finished(outcome) => {
            if !matches!(outcome, SeriesOutcome::Completed | SeriesOutcome::CompletedWithSkips) {
                problems.push(VerifyProblem::OutcomeNotSuccessful {
                    outcome: outcome.clone(),
                });
            }
            CompletionReport::Finished { outcome }
        }
    }
}

/// Счётчики потока за серию из манифеста: исчерпания пула и потери камеры. Оба — предупреждения:
/// задержанный кадр записан, а потерянный и так не числится в журнале (годность от них не зависит).
fn check_stream_losses(reader: &SeriesReader, warnings: &mut Vec<VerifyWarning>) -> (u64, CameraLostFrames) {
    let counters = &reader.manifest().counters;
    if counters.reader_pool_exhaustions > 0 {
        warnings.push(VerifyWarning::ReaderPoolExhausted {
            count: counters.reader_pool_exhaustions,
        });
    }
    // «Не считалось» предупреждением не становится: это свойство старой серии, а не находка в ней.
    if let CameraLostFrames::Counted(frames) = counters.camera_lost_frames
        && frames > 0
    {
        warnings.push(VerifyWarning::CameraLostFrames { frames });
    }
    (counters.reader_pool_exhaustions, counters.camera_lost_frames)
}

/// Читает каждый кадр и сверяет CRC; ошибки данных — в проблемы, ошибки ввода-вывода — наружу.
fn check_frame_bytes(reader: &mut SeriesReader, problems: &mut Vec<VerifyProblem>) -> Result<(), SeriesReadError> {
    let mut scratch = Vec::new();
    for position in 0..reader.written_frames().len() as u64 {
        let frame = FrameIndex(position);
        match reader.verify_frame_crc(frame, &mut scratch) {
            Ok(()) => {}
            Err(SeriesReadError::CrcMismatch { .. }) => problems.push(VerifyProblem::CrcMismatch { frame }),
            Err(SeriesReadError::FramesTruncated { .. }) => problems.push(VerifyProblem::FrameTruncated { frame }),
            Err(other) => return Err(other),
        }
    }
    Ok(())
}

fn check_timestamps(reader: &SeriesReader) -> TimestampReport {
    let times: Vec<i64> = reader
        .written_frames()
        .iter()
        .map(|frame| frame.sensor_timestamp.as_nanos())
        .collect();
    let intervals: Vec<u64> = times
        .windows(2)
        .map(|pair| u64::try_from(pair[1].saturating_sub(pair[0])).unwrap_or(0))
        .collect();
    let mut sorted = intervals.clone();
    sorted.sort_unstable();
    let Some(&median) = sorted.get(sorted.len() / 2) else {
        return TimestampReport {
            median_interval_nanos: None,
            gap_threshold_nanos: None,
            gaps: Vec::new(),
        };
    };
    // Дыру судит одна функция с потоком кадров (`camera_contract::sensor_cadence`): опора здесь — медиана
    // интервалов всей серии, а поток на лету берёт медиану последних интервалов.
    let threshold = sensor_cadence::gap_threshold_nanos(median);
    let gaps = intervals
        .iter()
        .enumerate()
        .filter_map(|(position, &interval_nanos)| {
            let missing_frames = sensor_cadence::frames_missing_in_interval(interval_nanos, median);
            (missing_frames > 0).then_some(TimestampGap {
                after_frame: FrameIndex(position as u64),
                interval_nanos,
                missing_frames,
            })
        })
        .collect();
    TimestampReport {
        median_interval_nanos: Some(median),
        gap_threshold_nanos: Some(threshold),
        gaps,
    }
}

/// Каждый номер кадра потока между записанными кадрами обязан быть назван пропуском.
fn check_sequence_losses(reader: &SeriesReader) -> SequenceLossReport {
    let named_sequences: BTreeSet<u64> = reader
        .skipped_frames()
        .iter()
        .filter_map(|skipped| skipped.sequence.map(|sequence| sequence.0))
        .collect();
    let discarded_by_interruptions: u64 = reader
        .interruptions()
        .iter()
        .map(|interruption| interruption.discarded)
        .sum();

    let mut named = 0u64;
    let mut unnamed: Vec<u64> = Vec::new();
    for pair in reader.written_frames().windows(2) {
        let (first, second) = (pair[0].sequence.0, pair[1].sequence.0);
        for missing in first.saturating_add(1)..second {
            if named_sequences.contains(&missing) {
                named += 1;
            } else {
                unnamed.push(missing);
            }
        }
    }
    // Кадры, выброшенные при прерывании, лежали в очереди после последнего записанного кадра
    // (рекордер закрывает серию на прерывании), поэтому дыры между записанными кадрами они не
    // закрывают: считаем их отдельным названным хвостом.
    let unnamed_total = unnamed.len() as u64;
    unnamed.truncate(MAX_LISTED_UNNAMED_SEQUENCES);
    SequenceLossReport {
        named,
        unnamed_total,
        discarded_at_interruptions: discarded_by_interruptions,
        unnamed_listed: unnamed,
    }
}

fn count_skips(reader: &SeriesReader) -> BTreeMap<SkipReason, u64> {
    let mut counts = BTreeMap::new();
    for skipped in reader.skipped_frames() {
        *counts.entry(skipped.reason).or_insert(0) += 1;
    }
    counts
}

/// Счётчики манифеста пишутся при закрытии; у оборванной серии их нет, и сверять нечего.
fn check_counters(reader: &SeriesReader, skipped: &BTreeMap<SkipReason, u64>, problems: &mut Vec<VerifyProblem>) {
    let manifest = reader.manifest();
    if manifest.outcome == SeriesOutcome::InProgress {
        return;
    }
    let written = reader.written_frames().len() as u64;
    if manifest.counters.written != written {
        problems.push(VerifyProblem::CountersDisagree {
            detail: format!("манифест: записано {}, в журнале {written}", manifest.counters.written),
        });
    }
    if &manifest.counters.skipped != skipped {
        problems.push(VerifyProblem::CountersDisagree {
            detail: format!(
                "манифест: пропуски {:?}, в журнале {skipped:?}",
                manifest.counters.skipped
            ),
        });
    }
    let interruptions = reader.interruptions().len() as u64;
    if manifest.counters.interruptions != interruptions {
        problems.push(VerifyProblem::CountersDisagree {
            detail: format!(
                "манифест: прерываний {}, в журнале {interruptions}",
                manifest.counters.interruptions
            ),
        });
    }
}

/// Длина `frames.bin` против журнала: каждый записанный кадр занимает шаг `frame_record_bytes`
/// (с добивкой). Лишние байты после последнего шага — предупреждение (оборванный кадр), а нехватка
/// байт — проблема: обрезан хвост или добивка последней записи.
fn check_frames_file_length(
    reader: &SeriesReader,
    problems: &mut Vec<VerifyProblem>,
    warnings: &mut Vec<VerifyWarning>,
) -> Result<(), SeriesReadError> {
    let expected = reader.written_frames().len() as u64 * reader.manifest().frame_record_bytes;
    let actual = reader.frames_file_len()?;
    if actual > expected {
        warnings.push(VerifyWarning::TrailingBytesInFrames {
            bytes: actual - expected,
        });
    }
    let already_named = problems
        .iter()
        .any(|problem| matches!(problem, VerifyProblem::FrameTruncated { .. }));
    if actual < expected && !already_named {
        problems.push(VerifyProblem::FramesFileShorterThanRecords {
            expected_bytes: expected,
            actual_bytes: actual,
        });
    }
    Ok(())
}

/// Гироскоп на интервале от первого до последнего кадра.
fn check_gyro(
    reader: &mut SeriesReader,
    policy: GyroPolicy,
    warnings: &mut Vec<VerifyWarning>,
) -> Result<Option<GyroReport>, SeriesReadError> {
    let (Some(first), Some(last)) = (reader.written_frames().first(), reader.written_frames().last()) else {
        return Ok(None);
    };
    let from = BoottimeNanos::from_nanos(first.sensor_timestamp.as_nanos());
    let to = BoottimeNanos::from_nanos(last.sensor_timestamp.as_nanos());
    let slice = reader.gyro_between(from, to, policy)?;
    if slice.coverage != GyroCoverage::Full {
        warnings.push(VerifyWarning::GyroNotCovering);
    }
    Ok(Some(GyroReport {
        from,
        to,
        coverage: slice.coverage,
        samples_in_interval: slice.samples.len() as u64,
    }))
}
