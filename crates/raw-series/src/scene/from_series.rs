//! Серия версии 1 как сцена из одного сегмента.
//!
//! Разбирает серию прежний читатель ([`SeriesReader`]), здесь — только перевод на язык сцены. Чего в серии не
//! было, то названо неизвестным: место потерь камеры, состояние видеокарты на старте, журнал.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use super::error::SceneReadError;
use super::frame::FramesFile;
use super::frame_line::{CameraLossBefore, SceneFrameLine};
use super::memory::SceneMemory;
use super::raw_result::ResultsFile;
use super::reader::{SceneCompletion, SceneFacts, SceneWarning};
use super::segment::{FrameSpan, SceneStream, SegmentFacts, SegmentId, SegmentOpening};
use super::tables::{LoadedSegment, SegmentEntry, StreamTable};
use super::warm_up::SceneWarmUp;
use crate::events::{FrameIndex, WrittenFrame};
use crate::manifest::FORMAT_VERSION;
use crate::place::FRAMES_FILE_NAME;
use crate::reader::{ReaderWarning, SeriesCompletion, SeriesReader};
use crate::sealed_json::Checksum;

/// Серия, переведённая на язык сцены.
pub(super) struct SeriesAsScene {
    pub facts: SceneFacts,
    pub stream: StreamTable,
    pub warnings: Vec<SceneWarning>,
}

pub(super) fn open_series(directory: &Path) -> Result<SeriesAsScene, SceneReadError> {
    let reader = SeriesReader::open(directory)?;
    let segment = load_single_segment(directory, &reader)?;
    let entry = SegmentEntry {
        facts: segment.facts.clone(),
        preloaded: Some(Arc::new(segment)),
    };
    let warnings = reader
        .warnings()
        .iter()
        .map(
            |ReaderWarning::UnfinishedLastLineDropped { file, bytes, .. }| SceneWarning::UnfinishedLineDropped {
                file: (*file).to_owned(),
                bytes: *bytes,
            },
        )
        .collect();
    Ok(SeriesAsScene {
        facts: facts_of(&reader),
        stream: StreamTable::new(SceneStream::Main, vec![entry]),
        warnings,
    })
}

fn facts_of(reader: &SeriesReader) -> SceneFacts {
    let manifest = reader.manifest();
    SceneFacts {
        format_version: FORMAT_VERSION,
        scene_id: manifest.series_id.0.clone(),
        origin: manifest.origin.clone(),
        environment: manifest.environment.clone(),
        build_revision: None,
        started: manifest.started,
        start_facts: manifest.start_facts.clone(),
        end_facts: manifest.end_facts.clone(),
        limits: None,
        memory: SceneMemory::NotRecorded,
        warm_up: SceneWarmUp::NotRecorded,
        cameras: Vec::new(),
        completion: match reader.completion() {
            SeriesCompletion::Finished(outcome) => SceneCompletion::SeriesEnded(outcome),
            SeriesCompletion::AbandonedWithoutOutcome => SceneCompletion::AbandonedWithoutOutcome,
        },
        camera_lost_frames: manifest.counters.camera_lost_frames,
        journal: None,
        config: Vec::new(),
    }
}

fn load_single_segment(directory: &Path, reader: &SeriesReader) -> Result<LoadedSegment, SceneReadError> {
    let manifest = reader.manifest();
    let passport = manifest
        .stream
        .clone()
        .into_passport()
        .map_err(|error| SceneReadError::Inconsistent {
            place: super::files::ScenePlace::whole(crate::place::MANIFEST_FILE_NAME),
            message: format!("калибровка виньетирования в паспорте потока: {error}"),
        })?;
    let file = File::open(directory.join(FRAMES_FILE_NAME))
        .map_err(|source| SceneReadError::io(super::files::ScenePlace::whole(FRAMES_FILE_NAME), source))?;
    let written = reader.written_frames();
    let named_skips: BTreeMap<_, _> = reader
        .skipped_frames()
        .iter()
        .filter_map(|skipped| skipped.sequence.map(|sequence| (sequence.0, skipped.reason)))
        .collect();
    Ok(LoadedSegment {
        facts: SegmentFacts {
            segment: SegmentId {
                stream: SceneStream::Main,
                number: 0,
            },
            run: 0,
            opening: SegmentOpening::StreamOpened,
            first_frame: FrameIndex(0),
            frames: written.len() as u64,
            span: written.iter().fold(None, |span, frame| {
                Some(FrameSpan::extend(span, frame.sequence, frame.sensor_timestamp))
            }),
            frames_file_bytes: written.len() as u64 * manifest.frame_record_bytes,
            camera_lost_frames: 0,
        },
        passport: Arc::new(passport),
        frames_file: FramesFile {
            name: Arc::from(FRAMES_FILE_NAME),
            file: Arc::new(file),
            regions: Arc::from(manifest.regions.clone()),
        },
        results_file: ResultsFile::none_for_series(),
        lines: written.iter().map(line_of).collect(),
        named_skips,
    })
}

/// Строка индекса серии на языке сцены: места потерь камеры в серии не записаны.
fn line_of(frame: &WrittenFrame) -> SceneFrameLine {
    SceneFrameLine {
        index: frame.index,
        sequence: frame.sequence,
        sensor_timestamp: frame.sensor_timestamp,
        offset: frame.offset,
        length: frame.length,
        crc32c: Checksum(frame.crc32c),
        camera_loss_before: CameraLossBefore::NotJudged,
        capture: frame.capture,
        raw_result: None,
    }
}
