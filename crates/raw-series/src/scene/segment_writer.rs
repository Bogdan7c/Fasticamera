//! Запись одного сегмента: заголовок, файл кадров и индекс.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use super::error::SceneWriteError;
use super::files::{ScenePlace, frame_index_name, frames_file_name, results_file_name, segment_header_name};
use super::frame_line::{CameraLossBefore, RawResultRef, SceneFrameLine};
use super::line_file::{LineFileWriter, create_new_file};
use super::manifest::{FileSeal, SceneId};
use super::segment::{FrameEncoding, FrameSpan, SegmentFacts, SegmentHeader, SegmentId, SegmentOpening};
use crate::durable::DurableWrite;
use crate::events::FrameIndex;
use crate::frame_bytes_writer::{FrameBytesWriteError, FrameBytesWriter, RecordedFrameBytes};
use crate::frames_io::WriteAlignment;
use crate::layout::{BufferLayout, FrameRegion};
use crate::sealed_json::{Checksum, JsonStyle, seal};
use crate::stream_record::StreamPassportRecord;
use crate::writer::FrameHeader;

/// Неизменная часть непрерывного потока: одинакова во всех его сегментах.
#[derive(Debug, Clone)]
pub(super) struct RunSource {
    pub passport: StreamPassportRecord,
    pub buffer: BufferLayout,
    pub regions: Vec<FrameRegion>,
}

/// С чего начинается сегмент.
#[derive(Debug, Clone)]
pub(super) struct SegmentStart {
    pub scene_id: SceneId,
    pub segment: SegmentId,
    pub run: u32,
    pub opening: SegmentOpening,
    pub first_frame: FrameIndex,
    /// Кратность записей, с которой поток уже пишется; `None` — поток только начинается, и кратность
    /// задаёт приёмник.
    pub run_alignment: Option<WriteAlignment>,
}

/// Текстовый файл, записанный целиком один раз: остаётся открытым, чтобы сбросить его на носитель при
/// закрытии сцены, а не ждать накопитель посреди записи.
#[derive(Debug)]
pub(super) struct WholeFile {
    file: File,
    pub seal: FileSeal,
}

impl WholeFile {
    pub(super) fn create(directory: &Path, name: &str, text: &[u8]) -> Result<Self, SceneWriteError> {
        let mut file = create_new_file(directory, name)?;
        file.write_all(text)
            .map_err(|source| SceneWriteError::from_io(ScenePlace::whole(name), source))?;
        Ok(Self {
            file,
            seal: FileSeal {
                name: name.to_owned(),
                bytes: text.len() as u64,
                crc32c: Checksum::of(text),
            },
        })
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }
}

/// Писатель сегмента.
#[derive(Debug)]
pub(super) struct SegmentWriter<Sink: DurableWrite> {
    header_file: WholeFile,
    frames: FrameBytesWriter<Sink>,
    index: LineFileWriter,
    /// Полные ответы камеры подряд. Создаётся вместе с индексом и пуст, пока у кадров нет капель.
    results: LineFileWriter,
    alignment: WriteAlignment,
    facts: SegmentFacts,
}

impl<Sink: DurableWrite> SegmentWriter<Sink> {
    /// Создаёт три файла сегмента. Приёмник кадров уже открыт вызывающим (`sink`).
    pub(super) fn create(
        directory: &Path,
        start: SegmentStart,
        source: &RunSource,
        sink: Sink,
    ) -> Result<Self, SceneWriteError> {
        let frames_name = frames_file_name(start.segment);
        let alignment = alignment_for_segment(start.run_alignment, sink.alignment(), &frames_name)?;
        let write_mode = sink.write_mode();
        let frames = FrameBytesWriter::new(sink, alignment, source.buffer, source.regions.clone());
        let header = SegmentHeader {
            scene_id: start.scene_id,
            segment: start.segment,
            run: start.run,
            opening: start.opening.clone(),
            first_frame: start.first_frame,
            passport: source.passport.clone(),
            buffer: source.buffer,
            regions: source.regions.clone(),
            frame_encoding: FrameEncoding::AsIs,
            frame_bytes: frames.frame_bytes(),
            record_alignment: alignment.block_bytes(),
            frame_record_bytes: frames.record_bytes(),
            write_mode,
        };
        let header_name = segment_header_name(start.segment);
        let mut header_text = seal(&header, JsonStyle::Document).map_err(|source| SceneWriteError::Serialize {
            place: ScenePlace::whole(&header_name),
            source,
        })?;
        header_text.push(b'\n');
        // Индекс создаётся раньше заголовка: по заголовку читатель оборванной сцены узнаёт о сегменте, и к
        // этому моменту индекс уже обязан существовать.
        let index = LineFileWriter::create(directory, &frame_index_name(start.segment))?;
        let results = LineFileWriter::create(directory, &results_file_name(start.segment))?;
        let header_file = WholeFile::create(directory, &header_name, &header_text)?;
        Ok(Self {
            header_file,
            frames,
            index,
            results,
            alignment,
            facts: SegmentFacts {
                segment: start.segment,
                run: start.run,
                opening: start.opening,
                first_frame: start.first_frame,
                frames: 0,
                span: None,
                frames_file_bytes: 0,
                camera_lost_frames: 0,
            },
        })
    }

    pub(super) fn facts(&self) -> &SegmentFacts {
        &self.facts
    }

    pub(super) fn alignment(&self) -> WriteAlignment {
        self.alignment
    }

    pub(super) fn frames(&self) -> &FrameBytesWriter<Sink> {
        &self.frames
    }

    /// Отправляет байты кадра приёмнику; в индекс кадр попадёт только после [`Self::commit_frame`].
    pub(super) fn write_bytes(
        &mut self,
        write: impl FnOnce(&mut FrameBytesWriter<Sink>) -> Result<RecordedFrameBytes, FrameBytesWriteError>,
    ) -> Result<RecordedFrameBytes, SceneWriteError> {
        let offset = self.frames.committed_bytes();
        write(&mut self.frames).map_err(|error| match error {
            FrameBytesWriteError::Io(source) => {
                let name = frames_file_name(self.facts.segment);
                SceneWriteError::from_io(ScenePlace::offset(name, offset), source)
            }
            FrameBytesWriteError::BufferLengthMismatch {
                expected_bytes,
                actual_bytes,
            } => SceneWriteError::BufferLengthMismatch {
                expected_bytes,
                actual_bytes,
            },
            FrameBytesWriteError::CellRejected { reason } => SceneWriteError::StagedFrameRejected { reason },
        })
    }

    /// Кладёт каплю ответа камеры в файл ответов. Зовётся после байтов кадра и до [`Self::commit_frame`]: строка
    /// индекса не должна называть каплю, которой ещё нет в файле.
    pub(super) fn write_raw_result(&mut self, bytes: &[u8]) -> Result<RawResultRef, SceneWriteError> {
        let offset = self.results.append_bytes(bytes)?;
        Ok(RawResultRef {
            offset,
            length: bytes.len() as u64,
            crc32c: Checksum::of(bytes),
        })
    }

    /// Дописывает кадр в индекс и только потом считает его записанным. `counted_loss` — сколько потерянных
    /// камерой кадров относится к сегменту (дыра до начала записи к сцене не относится).
    pub(super) fn commit_frame(
        &mut self,
        header: FrameHeader,
        camera_loss_before: CameraLossBefore,
        counted_loss: u64,
        recorded: RecordedFrameBytes,
        raw_result: Option<RawResultRef>,
    ) -> Result<FrameIndex, SceneWriteError> {
        let index = FrameIndex(self.facts.end_frame());
        self.index.append(&[SceneFrameLine {
            index,
            sequence: header.sequence,
            sensor_timestamp: header.sensor_timestamp,
            offset: self.frames.committed_bytes(),
            length: self.frames.frame_bytes(),
            crc32c: Checksum(recorded.crc32c),
            camera_loss_before,
            capture: header.capture,
            raw_result,
        }])?;
        self.frames.commit_record();
        self.facts.frames += 1;
        self.facts.frames_file_bytes = self.frames.committed_bytes();
        self.facts.camera_lost_frames += counted_loss;
        self.facts.span = Some(FrameSpan::extend(
            self.facts.span,
            header.sequence,
            header.sensor_timestamp,
        ));
        Ok(index)
    }

    /// Сбрасывает на носитель все четыре файла; пытается все, при нескольких ошибках возвращает первую.
    pub(super) fn sync(&mut self) -> io::Result<()> {
        let frames = self.frames.sync();
        let index = self.index.sync();
        let results = self.results.sync();
        let header = self.header_file.sync();
        frames.and(index).and(results).and(header)
    }

    /// Печати файлов сегмента, кроме файла кадров: у него суммы стоят на каждом кадре. Файл ответов камеры
    /// запечатан целиком: его хвост без капли в индексе — порча, а не «обрывок после отказа» (запись, не
    /// удавшаяся до конца, обрезается).
    pub(super) fn file_seals(&self) -> [FileSeal; 3] {
        [
            self.header_file.seal.clone(),
            self.index.file_seal(),
            self.results.file_seal(),
        ]
    }
}

/// Кратность записей сегмента. Поток пишется с одной кратностью от начала до конца: под неё готовятся ячейки
/// в другом потоке рекордера, и разрез файла не должен их обесценить.
/// * Новому файлу хватает меньшего (открылся через кэш) — пишем с прежней, она годится любому приёмнику.
/// * Новому файлу нужно больше, чем умеют ячейки, — честный отказ.
fn alignment_for_segment(
    run_alignment: Option<WriteAlignment>,
    sink_alignment: WriteAlignment,
    frames_name: &str,
) -> Result<WriteAlignment, SceneWriteError> {
    let Some(used) = run_alignment else {
        return Ok(sink_alignment);
    };
    if used.block_bytes().is_multiple_of(sink_alignment.block_bytes()) {
        Ok(used)
    } else {
        Err(SceneWriteError::SegmentAlignmentChanged {
            place: ScenePlace::whole(frames_name),
            required: sink_alignment.block_bytes(),
            used: used.block_bytes(),
        })
    }
}
