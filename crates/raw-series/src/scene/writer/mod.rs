//! Запись сцены: [`SceneWriter`] владеет каталогом сцены от первого кадра до итога.
//!
//! # Инварианты
//! * Строка индекса появляется только после того, как все байты кадра ушли в файл кадров.
//! * Потери рекордера внутри сцены не бывает: метода «записать пропуск» нет. Потерял кадр — закрой сцену
//!   ([`SceneWriter::finish`] с исходом `SceneEnding::RecorderLost`), последним останется последний целый кадр (FR69).
//! * Предел объёма соблюдает сам писатель: кадр, который не помещается, не пишется, а вызывающий узнаёт об
//!   этом ответом [`SceneFrameOutcome::SceneFull`], а не ошибкой.
//! * Сегмент по размеру файла режет сам писатель; новый сегмент по смене потока и после паузы начинает
//!   вызывающий ([`SceneWriter::change_stream`], [`SceneWriter::resume`]).
//! * После ошибки накопителя писатель «отравлен»: принять следующий кадр значило бы оставить в файле кадр,
//!   склеенный из кусков. Сцену можно только закрыть, всё записанное до ошибки остаётся целым.
//! * Посреди записи накопитель не ждут: `fsync` — один раз, при закрытии.
//!
//! # Как разложен модуль
//! Здесь — потоки кадров, пауза и закрытие. Датчики, звук, настройки и описания камер — `inputs`; опись памяти,
//! конец разгона и счётчик объёма — `start_facts`.

mod inputs;
mod reference_track;
mod start_facts;

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use shell_contract::clock::BoottimeNanos;

use super::audio_writer::AudioWriter;
use super::error::SceneWriteError;
use super::files::{ScenePlace, frames_file_name};
use super::manifest::{DataSync, FileSeal, JournalLink, SceneCounters, SceneManifest, SceneOutcome};
use super::manifest_file::{initial_manifest, link_journal, write_manifest};
use super::recording::{
    RawResultInput, SceneClosing, SceneFrameHeader, SceneFrameOutcome, SceneStart, SceneSummary, StreamSource,
};
use super::segment::{FramesNotRecorded, SceneStream, SegmentId, SegmentOpening};
use super::segment_writer::{RunSource, SegmentStart, SegmentWriter, WholeFile};
use super::sensor_hub::SensorHub;
use crate::durable::DurableWrite;
use crate::events::FrameIndex;
use crate::frame_bytes_writer::{FrameBytesWriteError, FrameBytesWriter, RecordedFrameBytes};
use crate::layout::{check_layout_matches_stream, resolve_regions};
use crate::manifest::InterruptionCause;
use crate::place::MANIFEST_FILE_NAME;
use crate::reference::ReferenceWriter;
use crate::staged_frame::{FrameStager, StagedFrame};
use crate::stream_record::StreamPassportRecord;
use crate::writer::FrameHeader;

/// Открывает приёмник байт кадров по пути файла; зовётся на каждый новый сегмент.
type OpenFramesSink<Sink> = Box<dyn FnMut(&Path) -> io::Result<Sink> + Send>;

/// Что называет записанный кадр в ссылках: номер и метка. Растут вместе, поэтому по номеру ищется делением пополам.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WrittenFrameKey {
    sequence: FrameSequence,
    sensor_timestamp: SensorTimestamp,
}

/// Один поток кадров в записи.
struct StreamTrack<Sink: DurableWrite> {
    source: RunSource,
    run: u32,
    current: SegmentWriter<Sink>,
    /// Последний кадр потока: номера и метки обязаны расти.
    last_frame: Option<FrameHeader>,
    /// Все записанные кадры потока по порядку: по ним проверяется ссылка «на записанном кадре» (конец разгона).
    written: Vec<WrittenFrameKey>,
    /// Последняя метка относится к текущему непрерывному потоку? Сразу после смены объектива метка новой
    /// камеры может оказаться чуть раньше последней метки старой: какое-то время они снимали вместе.
    last_frame_is_from_this_run: bool,
    /// Следующий кадр — первый после границы, за которой запись не шла: дыра перед ним к сцене не относится.
    next_frame_starts_coverage: bool,
}

/// Писатель сцены. Параметр `FramesSink` — куда идут байты кадров (по умолчанию обычный файл).
pub struct SceneWriter<FramesSink: DurableWrite = File> {
    directory: PathBuf,
    manifest: SceneManifest,
    open_frames_sink: OpenFramesSink<FramesSink>,
    tracks: BTreeMap<SceneStream, StreamTrack<FramesSink>>,
    /// Сегменты, в которые больше не пишут: ждут сброса на носитель.
    finished_segments: Vec<SegmentWriter<FramesSink>>,
    sensors: SensorHub,
    audio: AudioWriter,
    config_files: Vec<WholeFile>,
    /// Файлы описаний камер: остаются открытыми до сброса на носитель при закрытии.
    camera_files: Vec<WholeFile>,
    paused_at: Option<BoottimeNanos>,
    poisoned: bool,
    /// Дорожка эталонов, отданная на печать перед закрытием.
    reference: Option<ReferenceWriter>,
}

impl<FramesSink: DurableWrite> fmt::Debug for SceneWriter<FramesSink> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SceneWriter")
            .field("directory", &self.directory)
            .field("scene_id", &self.manifest.scene_id)
            .field("counters", &self.manifest.counters)
            .field("paused_at", &self.paused_at)
            .field("poisoned", &self.poisoned)
            .finish_non_exhaustive()
    }
}

impl SceneWriter<File> {
    /// Создаёт каталог сцены и пишет манифест с исходом `in_progress`. Кадры идут в обычные файлы.
    pub fn create(directory: &Path, start: SceneStart) -> Result<Self, SceneWriteError> {
        Self::create_with_frames_sink(directory, start, |frames_path| {
            OpenOptions::new().write(true).create_new(true).open(frames_path)
        })
    }
}

impl<FramesSink: DurableWrite> SceneWriter<FramesSink> {
    /// То же, но приёмник байт кадров каждого сегмента открывает `open_frames_sink` (получает путь файла).
    pub fn create_with_frames_sink(
        directory: &Path,
        start: SceneStart,
        open_frames_sink: impl FnMut(&Path) -> io::Result<FramesSink> + Send + 'static,
    ) -> Result<Self, SceneWriteError> {
        if directory.join(MANIFEST_FILE_NAME).exists() {
            return Err(SceneWriteError::AlreadyExists {
                directory: directory.to_owned(),
            });
        }
        fs::create_dir_all(directory).map_err(|source| SceneWriteError::from_io(ScenePlace::whole("."), source))?;
        let manifest = initial_manifest(start);
        write_manifest(directory, &manifest)?;
        Ok(Self {
            reference: None,
            directory: directory.to_owned(),
            manifest,
            open_frames_sink: Box::new(open_frames_sink),
            tracks: BTreeMap::new(),
            finished_segments: Vec::new(),
            sensors: SensorHub::default(),
            audio: AudioWriter::create(directory)?,
            config_files: Vec::new(),
            camera_files: Vec::new(),
            paused_at: None,
            poisoned: false,
        })
    }

    /// Счётчики к этому моменту (растут по ходу записи).
    pub fn counters(&self) -> SceneCounters {
        self.manifest.counters
    }

    // --- Потоки и кадры -------------------------------------------------------------------------------

    /// Поток камеры начинает давать кадры впервые в этой сцене.
    pub fn open_stream(&mut self, stream: SceneStream, source: StreamSource) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        if self.tracks.contains_key(&stream) {
            return Err(SceneWriteError::StreamAlreadyOpened { stream });
        }
        let source = resolve_source(source)?;
        let start = self.segment_start(
            SegmentId { stream, number: 0 },
            0,
            SegmentOpening::StreamOpened,
            FrameIndex(0),
        );
        let current = self.create_segment(start, &source)?;
        self.tracks.insert(
            stream,
            StreamTrack {
                source,
                run: 0,
                current,
                last_frame: None,
                written: Vec::new(),
                last_frame_is_from_this_run: false,
                next_frame_starts_coverage: true,
            },
        );
        Ok(())
    }

    /// Поток камеры сменился (объектив, режим, частота, перезапуск): дальше новый паспорт и новый сегмент.
    /// Подготовщик кадров ([`Self::frame_stager`]) нужно взять заново.
    pub fn change_stream(
        &mut self,
        stream: SceneStream,
        source: StreamSource,
        cause: InterruptionCause,
    ) -> Result<(), SceneWriteError> {
        self.change_stream_noting(stream, source, cause, None)
    }

    /// То же, что [`Self::change_stream`], и в заголовке нового сегмента названы кадры, которые рекордер принял от
    /// камеры, но при смене выбросил (`opening.frames_not_recorded_before`): пропуск явный, а не дыра в номерах.
    /// Противоречивое описание (номера не по порядку, кадров больше номеров) — отказ, сегмент не открывается.
    pub fn change_stream_after_unrecorded_frames(
        &mut self,
        stream: SceneStream,
        source: StreamSource,
        cause: InterruptionCause,
        unrecorded: FramesNotRecorded,
    ) -> Result<(), SceneWriteError> {
        unrecorded.check()?;
        self.change_stream_noting(stream, source, cause, Some(unrecorded))
    }

    fn change_stream_noting(
        &mut self,
        stream: SceneStream,
        source: StreamSource,
        cause: InterruptionCause,
        frames_not_recorded_before: Option<FramesNotRecorded>,
    ) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let source = resolve_source(source)?;
        let track = self.track(stream)?;
        let (next, first_frame) = next_segment(track);
        let run = track.run + 1;
        let opening = SegmentOpening::StreamChanged {
            cause,
            frames_not_recorded_before,
        };
        let start = self.segment_start(next, run, opening, first_frame);
        let segment = self.create_segment(start, &source)?;
        let track = self.track_mut(stream)?;
        track.source = source;
        track.run = run;
        track.last_frame_is_from_this_run = false;
        track.next_frame_starts_coverage = true;
        self.replace_segment(stream, segment)
    }

    /// Подготовщик ячеек под раскладку потока. Годен до смены потока: разрез файла по размеру и пауза его
    /// не обесценивают.
    pub fn frame_stager(&self, stream: SceneStream) -> Result<FrameStager, SceneWriteError> {
        Ok(self.track(stream)?.current.frames().stager())
    }

    /// Записывает кадр из ВСЕГО буфера камеры: вырезает области и считает сумму.
    pub fn write_frame(
        &mut self,
        stream: SceneStream,
        header: SceneFrameHeader,
        buffer: &[u8],
    ) -> Result<SceneFrameOutcome, SceneWriteError> {
        self.write_with(stream, header, RawResultInput::Absent, |frames| {
            frames.write_buffer(buffer)
        })
    }

    /// То же, что [`Self::write_frame`], и рядом полный ответ камеры на этот кадр (`raw_result`, E97): байты как
    /// отдала платформа, формат их писатель не разбирает. Пустая капля — отказ принять вызов.
    pub fn write_frame_with_raw_result(
        &mut self,
        stream: SceneStream,
        header: SceneFrameHeader,
        buffer: &[u8],
        raw_result: &[u8],
    ) -> Result<SceneFrameOutcome, SceneWriteError> {
        self.write_with(stream, header, RawResultInput::Present(raw_result), |frames| {
            frames.write_buffer(buffer)
        })
    }

    /// Записывает заранее подготовленную ячейку одной записью.
    pub fn write_staged_frame(
        &mut self,
        stream: SceneStream,
        header: SceneFrameHeader,
        cell: &StagedFrame,
    ) -> Result<SceneFrameOutcome, SceneWriteError> {
        self.write_with(stream, header, RawResultInput::Absent, |frames| frames.write_cell(cell))
    }

    /// То же, что [`Self::write_staged_frame`], и рядом полный ответ камеры на кадр (см.
    /// [`Self::write_frame_with_raw_result`]).
    pub fn write_staged_frame_with_raw_result(
        &mut self,
        stream: SceneStream,
        header: SceneFrameHeader,
        cell: &StagedFrame,
        raw_result: &[u8],
    ) -> Result<SceneFrameOutcome, SceneWriteError> {
        self.write_with(stream, header, RawResultInput::Present(raw_result), |frames| {
            frames.write_cell(cell)
        })
    }

    fn write_with(
        &mut self,
        stream: SceneStream,
        header: SceneFrameHeader,
        raw_result: RawResultInput<'_>,
        write: impl FnOnce(&mut FrameBytesWriter<FramesSink>) -> Result<RecordedFrameBytes, FrameBytesWriteError>,
    ) -> Result<SceneFrameOutcome, SceneWriteError> {
        self.ensure_healthy()?;
        if self.paused_at.is_some() {
            return Err(SceneWriteError::Paused);
        }
        if matches!(raw_result, RawResultInput::Present([])) {
            return Err(SceneWriteError::RawResultEmpty);
        }
        let track = self.track(stream)?;
        check_frame_order(stream, track, &header.frame)?;
        let record_bytes = track.current.frames().record_bytes();
        let segment_is_full = track.current.facts().frames > 0
            && track.current.facts().frames_file_bytes + record_bytes > self.manifest.limits.segment_bytes;
        // Предел сцены — только кадры сенсора: эталоны пишутся сверх него и сцену не укорачивают (FR76).
        if self.manifest.counters.frames_file_bytes.saturating_add(record_bytes) > self.manifest.limits.scene_bytes {
            return Ok(SceneFrameOutcome::SceneFull);
        }
        if segment_is_full {
            self.continue_run_in_new_segment(stream, SegmentOpening::FileSizeLimit)?;
        }

        let track = self.track_mut(stream)?;
        let counted_loss = if track.next_frame_starts_coverage {
            0
        } else {
            header.camera_loss_before.lost_frames()
        };
        let written = track.current.write_bytes(write).and_then(|recorded| {
            // Капля ложится в файл раньше строки индекса: строка не должна называть то, чего в файле ещё нет.
            let raw_result = match raw_result {
                RawResultInput::Absent => None,
                RawResultInput::Present(bytes) => Some(track.current.write_raw_result(bytes)?),
            };
            track.current.commit_frame(
                header.frame,
                header.camera_loss_before,
                counted_loss,
                recorded,
                raw_result,
            )
        });
        if written.is_ok() {
            track.written.push(WrittenFrameKey {
                sequence: header.frame.sequence,
                sensor_timestamp: header.frame.sensor_timestamp,
            });
            track.last_frame = Some(header.frame);
            track.last_frame_is_from_this_run = true;
            track.next_frame_starts_coverage = false;
        }
        let index = self.poison_on_storage_error(written)?;
        let counters = &mut self.manifest.counters;
        counters.written += 1;
        counters.camera_lost_frames += counted_loss;
        counters.frames_file_bytes += record_bytes;
        Ok(SceneFrameOutcome::Written(index))
    }

    // --- Пауза ----------------------------------------------------------------------------------------

    /// Запись встала на паузу: до [`Self::resume`] кадры не принимаются. Датчики и звук вызывающий решает
    /// сам: писатель их не запрещает.
    pub fn pause(&mut self, at: BoottimeNanos) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        if self.paused_at.is_some() {
            return Err(SceneWriteError::Paused);
        }
        self.paused_at = Some(at);
        Ok(())
    }

    /// Запись продолжается. Каждый поток начинает новый сегмент, причина которого называет паузу: читатель
    /// увидит её на своём месте, а не дыру неизвестного происхождения.
    pub fn resume(&mut self, at: BoottimeNanos) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let paused_at = self.paused_at.ok_or(SceneWriteError::NotPaused)?;
        if at < paused_at {
            return Err(SceneWriteError::ResumedBeforePause { paused_at, got: at });
        }
        let streams: Vec<SceneStream> = self.tracks.keys().copied().collect();
        for stream in streams {
            let opening = SegmentOpening::Resumed {
                paused_at,
                resumed_at: at,
            };
            self.continue_run_in_new_segment(stream, opening)?;
            self.track_mut(stream)?.next_frame_starts_coverage = true;
        }
        self.paused_at = None;
        Ok(())
    }

    // --- Закрытие -------------------------------------------------------------------------------------

    /// Закрывает сцену: сбрасывает все файлы на носитель, печатает журнал и атомарно пишет итоговый манифест.
    /// Допустимо и после ошибки записи: так фиксируется исход «нет места» и «накопитель отказал».
    ///
    /// Несброшенные данные и отсутствующий журнал — не ошибка закрытия, а факт о сцене: он стоит и в
    /// манифесте, и в [`SceneSummary`]. `Err` значит, что не записан сам манифест: сцена осталась без итога.
    pub fn finish(mut self, closing: SceneClosing) -> Result<SceneSummary, SceneWriteError> {
        let tracks = std::mem::take(&mut self.tracks);
        self.finished_segments
            .extend(tracks.into_values().map(|track| track.current));
        self.finished_segments.sort_by_key(|segment| segment.facts().segment);

        self.manifest.journal = link_journal(&self.directory, closing.journal);
        self.manifest.data_sync = match self.sync_data() {
            Ok(()) => DataSync::Synced,
            Err(error) => DataSync::Failed {
                message: error.to_string(),
            },
        };
        self.manifest.outcome = SceneOutcome::Ended {
            ending: closing.ending.clone(),
        };
        self.manifest.end_facts = Some(closing.end_facts);
        self.manifest.counters.reader_pool_exhaustions = closing.reader_pool_exhaustions;
        self.manifest.segments = self
            .finished_segments
            .iter()
            .map(|segment| segment.facts().clone())
            .collect();
        self.manifest.sensors = self.sensors.records();
        self.manifest.audio = self.audio.summary();
        self.manifest.files = self.all_file_seals();
        write_manifest(&self.directory, &self.manifest)?;
        Ok(SceneSummary {
            scene_id: self.manifest.scene_id,
            ending: closing.ending,
            counters: self.manifest.counters,
            data_sync: self.manifest.data_sync,
            journal: self.manifest.journal,
        })
    }

    /// Сбрасывает все файлы данных. Пытается каждый, при нескольких ошибках возвращает первую.
    fn sync_data(&mut self) -> io::Result<()> {
        let mut result = Ok(());
        for segment in &mut self.finished_segments {
            result = result.and(segment.sync());
        }
        for file in &mut self.config_files {
            result = result.and(file.sync());
        }
        for file in &mut self.camera_files {
            result = result.and(file.sync());
        }
        result = result.and(self.sensors.sync());
        result = result.and(self.audio.sync());
        if let Some(reference) = &mut self.reference {
            result = result.and(reference.sync());
        }
        if let JournalLink::Linked { file } = &self.manifest.journal {
            // Журнал пишет другой хозяин и сам его на носитель не сбрасывает.
            result = result.and(File::open(self.directory.join(&file.name)).and_then(|journal| journal.sync_all()));
        }
        result
    }

    fn all_file_seals(&self) -> Vec<FileSeal> {
        let mut seals: Vec<FileSeal> = self
            .finished_segments
            .iter()
            .flat_map(SegmentWriter::file_seals)
            .collect();
        seals.extend(self.sensors.file_seals());
        seals.push(self.audio.index_seal());
        seals.extend(self.config_files.iter().map(|file| file.seal.clone()));
        seals.extend(self.camera_files.iter().map(|file| file.seal.clone()));
        seals.extend(self.reference.iter().map(ReferenceWriter::index_seal));
        if let JournalLink::Linked { file } = &self.manifest.journal {
            seals.push(file.clone());
        }
        seals
    }

    // --- Внутреннее ----------------------------------------------------------------------------------

    fn ensure_healthy(&self) -> Result<(), SceneWriteError> {
        if self.poisoned {
            return Err(SceneWriteError::Poisoned);
        }
        Ok(())
    }

    /// Отравляет писатель, если ошибка могла оставить в файле обрывок. Отказ принять неверный вызов
    /// (не та длина, не тот порядок) в файлы ничего не отправил и записи не мешает.
    fn poison_on_storage_error<T>(&mut self, result: Result<T, SceneWriteError>) -> Result<T, SceneWriteError> {
        if let Err(
            SceneWriteError::OutOfSpace { .. }
            | SceneWriteError::Io { .. }
            | SceneWriteError::Serialize { .. }
            | SceneWriteError::SegmentAlignmentChanged { .. },
        ) = &result
        {
            self.poisoned = true;
        }
        result
    }

    fn track(&self, stream: SceneStream) -> Result<&StreamTrack<FramesSink>, SceneWriteError> {
        self.tracks
            .get(&stream)
            .ok_or(SceneWriteError::StreamNotOpened { stream })
    }

    fn track_mut(&mut self, stream: SceneStream) -> Result<&mut StreamTrack<FramesSink>, SceneWriteError> {
        self.tracks
            .get_mut(&stream)
            .ok_or(SceneWriteError::StreamNotOpened { stream })
    }

    /// Описание сегмента, начинающего новый непрерывный поток: кратность записей задаст приёмник.
    fn segment_start(
        &self,
        segment: SegmentId,
        run: u32,
        opening: SegmentOpening,
        first_frame: FrameIndex,
    ) -> SegmentStart {
        SegmentStart {
            scene_id: self.manifest.scene_id.clone(),
            segment,
            run,
            opening,
            first_frame,
            run_alignment: None,
        }
    }

    /// Тот же поток продолжается в новом файле: паспорт, раскладка и кратность записей прежние.
    fn continue_run_in_new_segment(
        &mut self,
        stream: SceneStream,
        opening: SegmentOpening,
    ) -> Result<(), SceneWriteError> {
        let track = self.track(stream)?;
        let (next, first_frame) = next_segment(track);
        let start = SegmentStart {
            run_alignment: Some(track.current.alignment()),
            ..self.segment_start(next, track.run, opening, first_frame)
        };
        let source = track.source.clone();
        let segment = self.create_segment(start, &source)?;
        self.replace_segment(stream, segment)
    }

    fn create_segment(
        &mut self,
        start: SegmentStart,
        source: &RunSource,
    ) -> Result<SegmentWriter<FramesSink>, SceneWriteError> {
        let frames_name = frames_file_name(start.segment);
        let created = (self.open_frames_sink)(&self.directory.join(&frames_name))
            .map_err(|source| SceneWriteError::from_io(ScenePlace::whole(&frames_name), source))
            .and_then(|sink| SegmentWriter::create(&self.directory, start, source, sink));
        self.poison_on_storage_error(created)
    }

    fn replace_segment(
        &mut self,
        stream: SceneStream,
        segment: SegmentWriter<FramesSink>,
    ) -> Result<(), SceneWriteError> {
        let previous = std::mem::replace(&mut self.track_mut(stream)?.current, segment);
        self.finished_segments.push(previous);
        Ok(())
    }
}

/// Имя и номер первого кадра сегмента, следующего за текущим.
fn next_segment<Sink: DurableWrite>(track: &StreamTrack<Sink>) -> (SegmentId, FrameIndex) {
    let facts = track.current.facts();
    let next = SegmentId {
        stream: facts.segment.stream,
        number: facts.segment.number + 1,
    };
    (next, FrameIndex(facts.end_frame()))
}

fn resolve_source(source: StreamSource) -> Result<RunSource, SceneWriteError> {
    let regions = resolve_regions(&source.buffer, &source.regions)?;
    check_layout_matches_stream(&source.buffer, &source.passport)?;
    Ok(RunSource {
        passport: StreamPassportRecord::from_passport(&source.passport),
        buffer: source.buffer,
        regions,
    })
}

/// Номер кадра растёт через всю сцену, метка времени — внутри непрерывного потока.
fn check_frame_order<Sink: DurableWrite>(
    stream: SceneStream,
    track: &StreamTrack<Sink>,
    frame: &FrameHeader,
) -> Result<(), SceneWriteError> {
    let Some(last) = &track.last_frame else {
        return Ok(());
    };
    let time_is_comparable = track.last_frame_is_from_this_run;
    let is_later =
        frame.sequence > last.sequence && (!time_is_comparable || frame.sensor_timestamp > last.sensor_timestamp);
    if is_later {
        Ok(())
    } else {
        Err(SceneWriteError::FrameOutOfOrder {
            stream,
            previous: last.sequence,
            got: frame.sequence,
        })
    }
}
