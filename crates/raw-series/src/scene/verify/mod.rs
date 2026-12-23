//! Проверка сцены: читает всё, что записано, и отвечает, цела ли она, а если нет — что испорчено первым.
//!
//! # Годна ли сцена
//! Сцена **годна** ([`SceneVerifyReport::is_usable`]), когда она закрыта итогом, в ней есть кадры и всё
//! записанное цело. ПРИЧИНА конца годности не отнимает: сцена, которую остановил предел объёма, потеря
//! рекордера или отказ накопителя, — целая сцена до своего последнего кадра (FR69). Этим она отличается от
//! серии версии 1, где недобранная длина — уже проблема.
//!
//! # Проблема и предупреждение
//! * Проблема — сцене нельзя верить как записи: испорченный байт, пропавший файл, дыра без объяснения.
//! * Предупреждение — с записью всё в порядке, но о чём-то стоит знать: камера потеряла кадры, гироскоп
//!   молчал, данные при закрытии не дошли до носителя.
//!
//! Проверка не останавливается на первой находке: испорченная строка индекса не мешает проверить остальные.

mod frames;
mod reference_frames;
mod references;
mod report;

use std::path::Path;

use shell_contract::clock::BoottimeNanos;

use self::frames::StreamWalk;
use self::report::Findings;
pub use self::report::{SceneProblem, SceneVerifyReport, SceneVerifyWarning, SensorReport, StreamReport};
use super::audio_line::{AudioLine, AudioTrackSummary};
use super::error::SceneReadError;
use super::files::{AUDIO_INDEX_FILE_NAME, ScenePlace};
use super::manifest::{DataSync, JournalLink, SceneManifest};
use super::reader::{SceneCompletion, SceneReader, SceneWarning, check_file_seal};
use super::recovery::segments_in_directory;
use super::segment::{FrameSpan, SegmentId};
use super::sensor_line::{SensorLine, SensorTrackSummary};
use super::sensor_reader::SensorLines;
use crate::gyro::{GyroCoverage, GyroPolicy};
use crate::place::MANIFEST_FILE_NAME;

/// Проверяет сцену версии 2. `Err` — сцена не читается вообще: испорчен манифест, неизвестная версия, отказал
/// накопитель. Всё, что найдено в читаемой сцене, — в [`SceneVerifyReport::problems`].
pub fn verify_scene(directory: &Path) -> Result<SceneVerifyReport, SceneReadError> {
    let mut reader = SceneReader::open(directory)?;
    let mut findings = Findings::default();
    if reader.completion() == &SceneCompletion::AbandonedWithoutOutcome {
        findings.problems.push(SceneProblem::AbandonedWithoutOutcome);
    }
    check_files(directory, &reader, &mut findings);
    let streams = check_streams(directory, &reader, &mut findings)?;
    if streams.iter().all(|stream| stream.frames == 0) {
        findings.problems.push(SceneProblem::NoFramesWritten);
    }
    let sensors = check_sensors(&reader, &mut findings)?;
    check_gyro_coverage(&reader, &mut findings)?;
    let audio = check_audio(&reader, &mut findings)?;
    if let Some(manifest) = reader.closed_manifest() {
        check_totals(manifest, &streams, (&sensors, audio), &mut findings);
        check_unlisted_segments(directory, &reader, &mut findings)?;
    }
    references::check_frame_references(&mut reader, &mut findings)?;
    reference_frames::check_reference_frames(directory, &mut findings)?;
    for warning in reader.warnings() {
        match warning {
            SceneWarning::FileMissing { file } => findings.push_missing_file(file),
            SceneWarning::TailDropped { .. } | SceneWarning::UnfinishedLineDropped { .. } => {
                findings.warnings.push(SceneVerifyWarning::Dropped(warning.clone()));
            }
        }
    }
    Ok(SceneVerifyReport {
        format_version: reader.facts().format_version,
        scene_id: reader.facts().scene_id.clone(),
        completion: reader.completion().clone(),
        streams,
        sensors,
        audio,
        problems: findings.problems,
        warnings: findings.warnings,
    })
}

/// Суммы всех файлов из манифеста и связь с журналом. Порчу внутри построчных файлов здесь только замечают:
/// место в них называют следующие проверки.
fn check_files(directory: &Path, reader: &SceneReader, findings: &mut Findings) {
    let seals = reader.closed_manifest().map_or(&[][..], |manifest| &manifest.files);
    for seal in seals {
        if let Err(error) = check_file_seal(directory, seal) {
            findings.push_file_problem(SceneProblem::FileDamaged {
                place: ScenePlace::whole(&seal.name),
                detail: error.to_string(),
            });
        }
    }
    match &reader.facts().journal {
        Some(JournalLink::Missing { reason }) => findings
            .problems
            .push(SceneProblem::JournalMissing { reason: reason.clone() }),
        // Сумма привязанного журнала проверена вместе с остальными файлами.
        Some(JournalLink::Linked { .. }) | None => {}
    }
}

fn check_streams(
    directory: &Path,
    reader: &SceneReader,
    findings: &mut Findings,
) -> Result<Vec<StreamReport>, SceneReadError> {
    let mut reports = Vec::new();
    for table in &reader.tables().streams {
        let mut walk = StreamWalk::new(table.stream);
        for entry in &table.segments {
            walk.check_segment(directory, &entry.facts, findings)?;
        }
        reports.push(walk.finish(table.segments.len() as u64, findings));
    }
    Ok(reports)
}

/// Проходит файлы всех датчиков: каждая строка цела, время растёт.
fn check_sensors(reader: &SceneReader, findings: &mut Findings) -> Result<Vec<SensorReport>, SceneReadError> {
    let mut reports = Vec::new();
    for (id, sensor) in reader.sensors() {
        let summary = check_sensor(reader.sensor_lines(id)?, &sensor.file, findings)?;
        reports.push(SensorReport {
            file: sensor.file.clone(),
            kind: sensor.kind,
            summary,
        });
    }
    Ok(reports)
}

/// Проходит файл одного датчика.
fn check_sensor(lines: SensorLines, file: &str, findings: &mut Findings) -> Result<SensorTrackSummary, SceneReadError> {
    let mut summary = SensorTrackSummary::default();
    for line in lines {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                findings.note(error)?;
                continue;
            }
        };
        if let SensorLine::Sample(sample) = &line
            && summary.last.is_some_and(|last| sample.time <= last)
        {
            findings.problems.push(SceneProblem::Disagreement {
                place: ScenePlace::whole(file),
                detail: format!("метка {} не позже предыдущей", sample.time.as_nanos()),
            });
        }
        summary.observe(&line);
    }
    if summary.loss_events > 0 {
        findings.warnings.push(SceneVerifyWarning::SensorSamplesLost {
            file: file.to_owned(),
            samples: summary.lost_samples,
            losses: summary.loss_events,
        });
    }
    Ok(summary)
}

/// Покрывает ли гироскоп съёмку. Судится каждый сегмент отдельно: на паузе показаний может не быть, и это не
/// дыра.
fn check_gyro_coverage(reader: &SceneReader, findings: &mut Findings) -> Result<(), SceneReadError> {
    let segments = reader.tables().streams.iter().flat_map(|table| &table.segments);
    for span in segments.filter_map(|entry| entry.facts.span) {
        let coverage = match gyro_coverage(reader, &span) {
            Ok(coverage) => coverage,
            // Испорченную строку и пропавший файл уже назвал проход по файлу: поиск по нему ничего не докажет.
            Err(SceneReadError::Damaged { .. } | SceneReadError::FileAbsent { .. }) => return Ok(()),
            Err(error) => return Err(error),
        };
        if coverage != GyroCoverage::Full {
            findings.warnings.push(SceneVerifyWarning::GyroNotCovering { coverage });
            return Ok(());
        }
    }
    Ok(())
}

/// Покрытие отрезка: проход окнами по секунде, чтобы память не росла с длиной сегмента. Отдаёт первую дыру.
fn gyro_coverage(reader: &SceneReader, span: &FrameSpan) -> Result<GyroCoverage, SceneReadError> {
    const WINDOW_NANOS: i64 = 1_000_000_000;
    let last = span.last_timestamp.as_nanos();
    let mut from = span.first_timestamp.as_nanos();
    loop {
        let to = last.min(from.saturating_add(WINDOW_NANOS));
        let slice = reader.gyro_between(
            BoottimeNanos::from_nanos(from),
            BoottimeNanos::from_nanos(to),
            GyroPolicy::default(),
        )?;
        if slice.coverage != GyroCoverage::Full || to >= last {
            return Ok(slice.coverage);
        }
        from = to;
    }
}

/// Проходит звук: каждая строка и каждый блок целы, блоки лежат подряд.
fn check_audio(reader: &SceneReader, findings: &mut Findings) -> Result<AudioTrackSummary, SceneReadError> {
    let mut summary = AudioTrackSummary::default();
    let Some(audio) = reader.audio() else {
        return Ok(summary);
    };
    let mut next_offset = 0u64;
    for line in audio.lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                findings.note(error)?;
                continue;
            }
        };
        if let AudioLine::Block(block) = &line {
            if summary.openings == 0 || block.offset != next_offset {
                findings.problems.push(SceneProblem::Disagreement {
                    place: ScenePlace::whole(AUDIO_INDEX_FILE_NAME),
                    detail: format!("блок звука {} стоит не на своём месте", summary.blocks),
                });
            }
            next_offset = block.offset.saturating_add(block.length);
            if let Err(error) = audio.read_block(block) {
                findings.note(error)?;
            }
        }
        summary.observe(&line);
    }
    if summary.gaps > 0 {
        findings
            .warnings
            .push(SceneVerifyWarning::AudioGaps { gaps: summary.gaps });
    }
    Ok(summary)
}

/// Итоги манифеста против того, что прочитано.
fn check_totals(
    totals: &SceneManifest,
    streams: &[StreamReport],
    tracks: (&[SensorReport], AudioTrackSummary),
    findings: &mut Findings,
) {
    let written: u64 = streams.iter().map(|stream| stream.frames).sum();
    let camera_lost: u64 = streams.iter().map(|stream| stream.camera_lost_frames).sum();
    let mut disagree = |what: &str| {
        findings.problems.push(SceneProblem::Disagreement {
            place: ScenePlace::whole(MANIFEST_FILE_NAME),
            detail: format!("итог «{what}» не сходится с файлами сцены"),
        });
    };
    if totals.counters.written != written || totals.counters.camera_lost_frames != camera_lost {
        disagree("счётчики кадров");
    }
    let (sensors, audio) = tracks;
    let manifest_sensors = totals.sensors.iter().map(|record| (&record.file, &record.summary));
    if !manifest_sensors.eq(sensors.iter().map(|sensor| (&sensor.file, &sensor.summary))) {
        disagree("датчики");
    }
    if totals.audio != audio {
        disagree("звук");
    }
    if let DataSync::Failed { message } = &totals.data_sync {
        findings.warnings.push(SceneVerifyWarning::DataNotSynced {
            message: message.clone(),
        });
    }
    if totals.counters.reader_pool_exhaustions > 0 {
        findings.warnings.push(SceneVerifyWarning::ReaderPoolExhausted {
            count: totals.counters.reader_pool_exhaustions,
        });
    }
}

fn check_unlisted_segments(
    directory: &Path,
    reader: &SceneReader,
    findings: &mut Findings,
) -> Result<(), SceneReadError> {
    let listed: Vec<SegmentId> = reader
        .tables()
        .streams
        .iter()
        .flat_map(|table| table.segments.iter().map(|entry| entry.facts.segment))
        .collect();
    let mut unlisted = segments_in_directory(directory)?;
    unlisted.retain(|segment| !listed.contains(segment));
    unlisted.sort_unstable();
    findings
        .warnings
        .extend(unlisted.into_iter().map(|segment| SceneVerifyWarning::UnlistedSegment {
            segment: segment.to_string(),
        }));
    Ok(())
}
