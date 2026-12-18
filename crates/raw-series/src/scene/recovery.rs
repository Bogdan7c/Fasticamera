//! Оборванная сцена: итогового манифеста нет, оглавление восстанавливается по заголовкам и индексам.
//!
//! Правило одно: поток читается до последнего ЦЕЛОГО кадра. Целый — у которого цела строка индекса, все
//! байты на месте и сошлась сумма. Всё, что дальше, отбрасывается с предупреждением: после обрыва питания
//! более поздние файлы могли дойти до носителя, а более ранние — нет, и склеивать их через дыру нельзя.

use std::collections::BTreeMap;
use std::path::Path;

use super::error::SceneReadError;
use super::files::{SEGMENT_HEADER_SUFFIX, ScenePlace, frame_index_name, segment_header_name};
use super::frame::FrameBytes;
use super::frame_line::SceneFrameLine;
use super::line_file::LineFile;
use super::raw_result::{RawResultBlob, ResultsFile};
use super::reader::SceneWarning;
use super::segment::{FrameSpan, SceneStream, SegmentFacts, SegmentHeader, SegmentId, SegmentOpening};
use super::tables::{FrameLineChecker, SegmentEntry, StreamTable, open_frames_file, read_segment_header};
use crate::events::FrameIndex;

/// Восстановленные потоки и то, что пришлось отбросить.
pub(super) struct RecoveredStreams {
    pub streams: Vec<StreamTable>,
    pub warnings: Vec<SceneWarning>,
}

/// Находит сегменты в каталоге и восстанавливает потоки.
pub(super) fn recover_streams(directory: &Path) -> Result<RecoveredStreams, SceneReadError> {
    let mut by_stream: BTreeMap<SceneStream, Vec<SegmentId>> = BTreeMap::new();
    for segment in segments_in_directory(directory)? {
        by_stream.entry(segment.stream).or_default().push(segment);
    }
    let mut recovered = RecoveredStreams {
        streams: Vec::new(),
        warnings: Vec::new(),
    };
    for (stream, mut segments) in by_stream {
        segments.sort_unstable();
        let mut entries = Vec::new();
        let mut next_frame = 0u64;
        for (position, segment) in segments.into_iter().enumerate() {
            let outcome = recover_segment(directory, segment, position, next_frame)?;
            if let Some(facts) = outcome.facts {
                next_frame = facts.end_frame();
                entries.push(SegmentEntry { facts, preloaded: None });
            }
            if let Some(dropped) = outcome.dropped {
                recovered.warnings.push(dropped);
                break;
            }
        }
        recovered.streams.push(StreamTable::new(stream, entries));
    }
    Ok(recovered)
}

/// Имена сегментов, заголовки которых лежат в каталоге.
pub(super) fn segments_in_directory(directory: &Path) -> Result<Vec<SegmentId>, SceneReadError> {
    let to_error = |source| SceneReadError::io(ScenePlace::whole("."), source);
    let mut segments = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(to_error)? {
        let file_name = entry.map_err(to_error)?.file_name();
        let segment = file_name
            .to_str()
            .and_then(|name| name.strip_suffix(SEGMENT_HEADER_SUFFIX))
            .and_then(SegmentId::parse);
        segments.extend(segment);
    }
    Ok(segments)
}

/// Что вышло с сегментом.
struct SegmentRecovery {
    /// `None` — сегмент не читается совсем.
    facts: Option<SegmentFacts>,
    /// Почему поток дальше не читается; `None` — сегмент цел до конца.
    dropped: Option<SceneWarning>,
}

impl SegmentRecovery {
    fn unreadable(place: ScenePlace, reason: String) -> Self {
        Self {
            facts: None,
            dropped: Some(SceneWarning::TailDropped { place, reason }),
        }
    }
}

fn recover_segment(
    directory: &Path,
    segment: SegmentId,
    expected_number: usize,
    expected_first_frame: u64,
) -> Result<SegmentRecovery, SceneReadError> {
    let header_place = ScenePlace::whole(segment_header_name(segment));
    if segment.number as usize != expected_number {
        let reason = format!("нет сегмента {expected_number:04}, после него кадры не склеиваются");
        return Ok(SegmentRecovery::unreadable(header_place, reason));
    }
    let header = match read_segment_header(directory, segment) {
        Ok(header) => header,
        Err(error) => return unreadable_unless_io(header_place, error),
    };
    if header.first_frame.0 != expected_first_frame {
        let reason = format!(
            "сегмент начинается с кадра {}, а целых кадров до него {expected_first_frame}",
            header.first_frame.0
        );
        return Ok(SegmentRecovery::unreadable(header_place, reason));
    }
    match recover_whole_frames(directory, &header) {
        Ok((lines, dropped)) => Ok(SegmentRecovery {
            facts: Some(facts_of(&header, &lines)),
            dropped,
        }),
        Err(error) => unreadable_unless_io(header_place, error),
    }
}

/// Повреждённый или пропавший файл оборванной сцены — ожидаемый исход, а отказ самого накопителя при чтении —
/// ошибка: молча укоротить сцену из-за него нельзя.
fn unreadable_unless_io(place: ScenePlace, error: SceneReadError) -> Result<SegmentRecovery, SceneReadError> {
    match error {
        SceneReadError::Io { place, source } if source.kind() != std::io::ErrorKind::NotFound => {
            Err(SceneReadError::Io { place, source })
        }
        other => Ok(SegmentRecovery::unreadable(place, other.to_string())),
    }
}

/// Целые кадры сегмента с начала и первое место, где они кончились.
fn recover_whole_frames(
    directory: &Path,
    header: &SegmentHeader,
) -> Result<(Vec<SceneFrameLine>, Option<SceneWarning>), SceneReadError> {
    let index = LineFile::open(directory, &frame_index_name(header.segment))?;
    let frames_file = open_frames_file(directory, header)?;
    let results_file = ResultsFile::open(directory, header.segment)?;
    let mut checker = FrameLineChecker::new(header);
    let mut lines = Vec::new();
    let mut dropped = None;
    for raw in index.lines() {
        let raw = raw?;
        match checker.accept(&raw) {
            Ok(line) => lines.push(line),
            Err(error) => {
                dropped = Some(SceneWarning::TailDropped {
                    place: raw.place,
                    reason: error.to_string(),
                });
                break;
            }
        }
    }
    // Строка индекса могла дойти до носителя раньше байтов кадра и его капли ответа камеры: с конца отбрасываем
    // кадры, чьи байты или капля не сходятся. Обычно хватает одной проверки — последний кадр цел. Хвост файла
    // ответов за последней целой каплей не мешает: капли читаются по индексу, а не по длине файла.
    let mut scratch = Vec::new();
    while let Some(last) = lines.last() {
        let bytes = FrameBytes::new(&frames_file, header.segment.stream, last);
        scratch.resize(usize::try_from(bytes.length()).unwrap_or(0), 0);
        let blob = last
            .raw_result
            .map(|reference| RawResultBlob::new(&results_file, reference, header.segment.stream, last.index));
        let whole = bytes
            .read_into(&mut scratch)
            .map_err(|error| (bytes.place(), error))
            .and_then(|()| {
                blob.as_ref().map_or(Ok(()), |blob| {
                    blob.read().map(|_| ()).map_err(|error| (blob.place(), error))
                })
            });
        match whole {
            Ok(()) => break,
            Err((_, SceneReadError::Io { place, source })) => return Err(SceneReadError::Io { place, source }),
            Err((place, error)) => {
                dropped = Some(SceneWarning::TailDropped {
                    place,
                    reason: error.to_string(),
                });
                lines.pop();
            }
        }
    }
    Ok((lines, dropped))
}

/// Строка оглавления по восстановленным кадрам: то же, что записал бы писатель при закрытии.
fn facts_of(header: &SegmentHeader, lines: &[SceneFrameLine]) -> SegmentFacts {
    let starts_coverage = !matches!(header.opening, SegmentOpening::FileSizeLimit);
    let camera_lost_frames = lines
        .iter()
        .enumerate()
        .filter(|(position, _)| *position > 0 || !starts_coverage)
        .map(|(_, line)| line.camera_loss_before.lost_frames())
        .sum();
    SegmentFacts {
        segment: header.segment,
        run: header.run,
        opening: header.opening.clone(),
        first_frame: FrameIndex(header.first_frame.0),
        frames: lines.len() as u64,
        span: lines.iter().fold(None, |span, line| {
            Some(FrameSpan::extend(span, line.sequence, line.sensor_timestamp))
        }),
        frames_file_bytes: lines.len() as u64 * header.frame_record_bytes,
        camera_lost_frames,
    }
}
