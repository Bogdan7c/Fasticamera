//! Оглавление сцены в памяти: потоки, их сегменты и паспорта.
//!
//! # Сколько это занимает
//! В памяти лежит строка на сегмент и паспорт на непрерывный поток. Индекс кадров загружается по одному
//! сегменту ([`LoadedSegment`]), а размер сегмента ограничен пределом файла: память читателя не растёт с
//! длиной сцены.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use camera_contract::frame_passport::{RawFramePassport, StreamPassport};

use super::error::SceneReadError;
use super::files::{ScenePlace, frame_index_name, frames_file_name, segment_header_name};
use super::frame::{FrameBytes, FramesFile, SceneFrame};
use super::frame_line::SceneFrameLine;
use super::line_file::{LineFile, RawLine};
use super::raw_result::{RawResultBlob, ResultsFile};
use super::segment::{SceneStream, SegmentFacts, SegmentHeader, SegmentId};
use crate::manifest::SkipReason;
use crate::sealed_json::unseal;

/// Потоки сцены. Общее для читателя и всех его лент.
#[derive(Debug)]
pub(super) struct SceneTables {
    pub directory: PathBuf,
    pub streams: Vec<StreamTable>,
    /// Сцена без итога: в индексе за последним целым кадром могут лежать лишние строки.
    pub is_recovered: bool,
}

/// Один поток: сегменты по порядку.
#[derive(Debug)]
pub(super) struct StreamTable {
    pub stream: SceneStream,
    pub segments: Vec<SegmentEntry>,
    /// Паспорт каждого непрерывного потока: один `Arc` на все его сегменты (см. [`super::segment`]).
    run_passports: Vec<OnceLock<Arc<StreamPassport>>>,
}

#[derive(Debug)]
pub(super) struct SegmentEntry {
    pub facts: SegmentFacts,
    /// Серия версии 1 загружается сразу: она короткая, и её индекс читает прежний читатель.
    pub preloaded: Option<Arc<LoadedSegment>>,
}

/// Сегмент с загруженным индексом.
#[derive(Debug)]
pub(super) struct LoadedSegment {
    pub facts: SegmentFacts,
    pub passport: Arc<StreamPassport>,
    pub frames_file: FramesFile,
    pub results_file: ResultsFile,
    pub lines: Vec<SceneFrameLine>,
    /// Кадры, о потере которых рекордер сказал сам. Бывает только у серии версии 1.
    pub named_skips: BTreeMap<u64, SkipReason>,
}

impl LoadedSegment {
    /// Кадр по месту в сегменте.
    pub(super) fn frame(&self, position: usize) -> Option<SceneFrame> {
        let line = self.lines.get(position)?;
        let stream = self.facts.segment.stream;
        Some(SceneFrame {
            stream,
            index: line.index,
            segment: self.facts.segment,
            passport: RawFramePassport {
                stream: Arc::clone(&self.passport),
                sequence: line.sequence,
                sensor_timestamp: line.sensor_timestamp,
                capture: line.capture,
            },
            camera_loss_before: line.camera_loss_before,
            bytes: FrameBytes::new(&self.frames_file, stream, line),
            raw_result: line
                .raw_result
                .map(|reference| RawResultBlob::new(&self.results_file, reference, stream, line.index)),
        })
    }
}

impl StreamTable {
    pub(super) fn new(stream: SceneStream, segments: Vec<SegmentEntry>) -> Self {
        let runs = segments
            .iter()
            .map(|entry| entry.facts.run as usize + 1)
            .max()
            .unwrap_or(0);
        Self {
            stream,
            segments,
            run_passports: (0..runs).map(|_| OnceLock::new()).collect(),
        }
    }

    /// Кадров в потоке.
    pub(super) fn frames(&self) -> u64 {
        self.segments.last().map_or(0, |entry| entry.facts.end_frame())
    }

    /// Паспорт непрерывного потока. Первый сегмент его заводит, остальные обязаны нести такой же.
    fn run_passport(&self, header: &SegmentHeader, place: &ScenePlace) -> Result<Arc<StreamPassport>, SceneReadError> {
        let inconsistent = |message: String| SceneReadError::Inconsistent {
            place: place.clone(),
            message,
        };
        let passport = header
            .passport
            .clone()
            .into_passport()
            .map_err(|error| inconsistent(format!("калибровка виньетирования в паспорте потока: {error}")))?;
        let slot = self
            .run_passports
            .get(header.run as usize)
            .ok_or_else(|| inconsistent(format!("номер непрерывного потока {} не из этой сцены", header.run)))?;
        let shared = slot.get_or_init(|| Arc::new(passport.clone()));
        if **shared == passport {
            Ok(Arc::clone(shared))
        } else {
            Err(inconsistent(
                "паспорт отличается от паспорта того же непрерывного потока в другом сегменте".to_owned(),
            ))
        }
    }
}

impl SceneTables {
    pub(super) fn stream(&self, stream: SceneStream) -> Result<&StreamTable, SceneReadError> {
        self.streams
            .iter()
            .find(|table| table.stream == stream)
            .ok_or(SceneReadError::StreamAbsent { stream })
    }

    /// Загружает сегмент: заголовок, паспорт и индекс кадров.
    pub(super) fn load_segment(
        &self,
        table: &StreamTable,
        position: usize,
    ) -> Result<Arc<LoadedSegment>, SceneReadError> {
        let entry = &table.segments[position];
        if let Some(preloaded) = &entry.preloaded {
            return Ok(Arc::clone(preloaded));
        }
        let facts = &entry.facts;
        let header = read_segment_header(&self.directory, facts.segment)?;
        let header_place = ScenePlace::whole(segment_header_name(facts.segment));
        if header.run != facts.run || header.opening != facts.opening || header.first_frame != facts.first_frame {
            return Err(SceneReadError::Inconsistent {
                place: header_place,
                message: "заголовок сегмента расходится с манифестом сцены".to_owned(),
            });
        }
        let passport = table.run_passport(&header, &header_place)?;
        let lines = self.load_frame_lines(&header, facts.frames)?;
        Ok(Arc::new(LoadedSegment {
            facts: facts.clone(),
            passport,
            frames_file: open_frames_file(&self.directory, &header)?,
            results_file: ResultsFile::open(&self.directory, header.segment)?,
            lines,
            named_skips: BTreeMap::new(),
        }))
    }

    /// Индекс сегмента: ровно `frames` строк, каждая цела и стоит на своём месте.
    fn load_frame_lines(&self, header: &SegmentHeader, frames: u64) -> Result<Vec<SceneFrameLine>, SceneReadError> {
        let name = frame_index_name(header.segment);
        let file = LineFile::open(&self.directory, &name)?;
        let mut checker = FrameLineChecker::new(header);
        let mut lines = Vec::new();
        for raw in file.lines() {
            let raw = raw?;
            if lines.len() as u64 == frames {
                if self.is_recovered {
                    break;
                }
                return Err(SceneReadError::Inconsistent {
                    place: raw.place,
                    message: format!("в индексе больше строк, чем кадров в манифесте ({frames})"),
                });
            }
            lines.push(checker.accept(&raw)?);
        }
        if lines.len() as u64 != frames {
            return Err(SceneReadError::Damaged {
                place: ScenePlace::whole(name),
                message: format!("индекс обрезан: строк {}, а кадров в манифесте {frames}", lines.len()),
            });
        }
        Ok(lines)
    }
}

/// Проверяет, что строки индекса идут подряд и описывают файл кадров без дыр и наложений.
#[derive(Debug)]
pub(super) struct FrameLineChecker {
    next_index: u64,
    next_offset: u64,
    frame_bytes: u64,
    frame_record_bytes: u64,
    previous_sequence: Option<u64>,
}

impl FrameLineChecker {
    pub(super) fn new(header: &SegmentHeader) -> Self {
        Self {
            next_index: header.first_frame.0,
            next_offset: 0,
            frame_bytes: header.frame_bytes,
            frame_record_bytes: header.frame_record_bytes,
            previous_sequence: None,
        }
    }

    /// Разбирает и сверяет следующую строку.
    pub(super) fn accept(&mut self, raw: &RawLine) -> Result<SceneFrameLine, SceneReadError> {
        let line: SceneFrameLine = raw.unseal()?;
        let problem = if line.index.0 != self.next_index {
            Some(format!("номер кадра {}, ждали {}", line.index.0, self.next_index))
        } else if line.offset != self.next_offset {
            Some(format!("смещение кадра {}, ждали {}", line.offset, self.next_offset))
        } else if line.length != self.frame_bytes {
            Some(format!(
                "длина кадра {} Б, по заголовку {} Б",
                line.length, self.frame_bytes
            ))
        } else if self
            .previous_sequence
            .is_some_and(|previous| line.sequence.0 <= previous)
        {
            Some(format!("номер кадра камеры {} не растёт", line.sequence.0))
        } else {
            None
        };
        if let Some(message) = problem {
            return Err(SceneReadError::Inconsistent {
                place: raw.place.clone(),
                message,
            });
        }
        self.next_index += 1;
        self.next_offset += self.frame_record_bytes;
        self.previous_sequence = Some(line.sequence.0);
        Ok(line)
    }

    /// Пропускает строку, которую не удалось прочитать: следующая судится так, будто эта была на месте.
    pub(super) fn skip_damaged(&mut self) {
        self.next_index += 1;
        self.next_offset += self.frame_record_bytes;
    }

    /// Номер кадра, чью строку ждём следующей.
    pub(super) fn next_index(&self) -> u64 {
        self.next_index
    }
}

/// Читает и проверяет заголовок сегмента.
pub(super) fn read_segment_header(directory: &Path, segment: SegmentId) -> Result<SegmentHeader, SceneReadError> {
    let name = segment_header_name(segment);
    let place = ScenePlace::whole(&name);
    let text = std::fs::read(directory.join(&name)).map_err(|source| SceneReadError::io(place.clone(), source))?;
    let text = text.strip_suffix(b"\n").unwrap_or(&text);
    let header: SegmentHeader = unseal(text).map_err(|error| SceneReadError::unseal(place.clone(), &error))?;
    if header.segment != segment {
        return Err(SceneReadError::Inconsistent {
            place,
            message: format!("в файле заголовок другого сегмента: {}", header.segment),
        });
    }
    Ok(header)
}

/// Открывает файл кадров сегмента.
pub(super) fn open_frames_file(directory: &Path, header: &SegmentHeader) -> Result<FramesFile, SceneReadError> {
    let name = frames_file_name(header.segment);
    let file =
        File::open(directory.join(&name)).map_err(|source| SceneReadError::io(ScenePlace::whole(&name), source))?;
    Ok(FramesFile {
        name: Arc::from(name),
        file: Arc::new(file),
        regions: Arc::from(header.regions.clone()),
    })
}
