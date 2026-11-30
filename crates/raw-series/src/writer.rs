//! Запись серии: `SeriesWriter` владеет каталогом серии на время записи.
//!
//! # Инварианты
//! * `frames.bin` содержит ровно записанные кадры подряд: каждый — запись-шаг `frame_record_bytes`
//!   (полезные `frame_bytes` и добивка нулями до кратности блоку приёмника, см. [`crate::frames_io`]);
//!   строка `written` в журнале появляется ТОЛЬКО после того, как все байты кадра ушли в файл;
//! * CRC считается по тем же байтам, что записаны (после вырезки областей);
//! * после первой ошибки записи писатель «отравлен»: новые кадры не принимаются (иначе в файле
//!   образуется кадр, склеенный из кусков разных кадров), серию можно только закрыть [`SeriesWriter::finish`];
//! * потеря кадра не молчит: `record_skip` и `record_interruption` дописывают событие в журнал.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, StreamPassport};
use serde::Serialize;
use shell_contract::motion::GyroSample;

use crate::crc32c::Crc32c;
use crate::durable::{DurableWrite, flush_and_sync};
use crate::error::SeriesWriteError;
use crate::events::{FrameEvent, FrameIndex, Interruption, SkippedFrame, WrittenFrame};
use crate::frames_io::{FramesIoFacts, FramesWriteMode, WriteAlignment};
use crate::gyro::GyroSummary;
use crate::layout::{BufferLayout, FrameRegion, frame_bytes, resolve_regions};
use crate::manifest::{
    CameraLostFrames, EnvironmentFacts, FORMAT_MARKER, FORMAT_VERSION, InterruptionCause, RecordingEnvironment,
    RequestedSeries, SeriesCounters, SeriesId, SeriesManifest, SeriesOrigin, SeriesOutcome, SeriesStamp,
};
use crate::place::{FRAME_LOG_FILE_NAME, FRAMES_FILE_NAME, FilePlace, GYRO_FILE_NAME, MANIFEST_FILE_NAME, SeriesFile};
use crate::record_writer::{RecordRoute, RecordWriter};
use crate::staged_frame::{FrameStager, StagedFrame};
use crate::stream_record::StreamPassportRecord;

/// Всё, что известно о серии в её начале.
#[derive(Debug, Clone)]
pub struct SeriesStart {
    pub series_id: SeriesId,
    pub origin: SeriesOrigin,
    /// Длина и области, как их просили. Области решаются по `buffer`.
    pub requested: RequestedSeries,
    pub environment: RecordingEnvironment,
    pub stream: Arc<StreamPassport>,
    /// Раскладка буфера камеры — из описания буфера, не выведенная.
    pub buffer: BufferLayout,
    pub started: SeriesStamp,
    pub start_facts: EnvironmentFacts,
}

/// Заголовок кадра: то, что идёт в журнал вместе с байтами.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameHeader {
    pub sequence: FrameSequence,
    pub sensor_timestamp: SensorTimestamp,
    pub capture: FrameCaptureMeta,
}

/// Почему серия закончена (решает вызывающий; писатель выводит из неё итог).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesTermination {
    /// Набрали нужную длину.
    ReachedRequestedLength,
    OutOfSpace,
    CameraInterrupted {
        cause: InterruptionCause,
    },
    WriteFailed {
        message: String,
    },
    Cancelled,
}

/// Закрывающие факты серии.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosingFacts {
    pub termination: SeriesTermination,
    pub end_facts: EnvironmentFacts,
    /// Сколько раз за серию reader камеры упёрся в предел пула (кадр при этом не потерян, а задержан).
    /// Пишется в счётчики манифеста (`reader_pool_exhaustions`).
    pub reader_pool_exhaustions: u64,
    /// Сколько кадров камера потеряла за серию до потока (дыры в метках сенсора). Рекордер передаёт
    /// `Counted(N)`; `NotCounted` — только когда счёт недоступен (аварийное закрытие брошенной серии).
    pub camera_lost_frames: CameraLostFrames,
}

/// Итог закрытой серии.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesSummary {
    pub series_id: SeriesId,
    pub outcome: SeriesOutcome,
    pub counters: SeriesCounters,
    pub gyro: GyroSummary,
    /// Байт в `frames.bin` без учёта оборванных хвостов (записи-шаги, с добивкой).
    pub frames_bytes_written: u64,
    /// Режим записи `frames.bin` и сколько кадров ушло без копии / через копию.
    /// В коробке: итог лежит внутри `LastSeries`/`RecorderStatus`, и без неё самый крупный вариант статуса
    /// разрастался бы из-за редко нужного поля.
    pub frames_io: Box<FramesIoFacts>,
}

/// Писатель серии. Параметр `FramesSink` — куда идут байты кадров (по умолчанию файл `frames.bin`).
#[derive(Debug)]
pub struct SeriesWriter<FramesSink: DurableWrite = File> {
    directory: PathBuf,
    manifest: SeriesManifest,
    frames: FramesSink,
    frame_log: File,
    gyro_log: File,
    /// Область буфера под вырезки, не лежащие одним куском; переиспользуется между кадрами.
    gather_scratch: Vec<u8>,
    /// Выравнивание записей под требование приёмника `frames.bin`.
    record_writer: RecordWriter,
    frames_bytes_written: u64,
    poisoned: bool,
}

impl SeriesWriter<File> {
    /// Создаёт каталог серии, пишет манифест с `InProgress` и открывает файлы.
    pub fn create(directory: &Path, start: SeriesStart) -> Result<Self, SeriesWriteError> {
        Self::create_with_frames_sink(directory, start, |frames_path| {
            OpenOptions::new().write(true).create_new(true).open(frames_path)
        })
    }
}

impl<FramesSink: DurableWrite> SeriesWriter<FramesSink> {
    /// То же, что [`SeriesWriter::create`], но приёмник байт кадров создаёт `open_frames_sink`
    /// (получает путь `frames.bin`). Нужен тестам (подставной накопитель без места) и
    /// будущим приёмникам; сам файл остаётся обычным `frames.bin`.
    pub fn create_with_frames_sink(
        directory: &Path,
        start: SeriesStart,
        open_frames_sink: impl FnOnce(&Path) -> io::Result<FramesSink>,
    ) -> Result<Self, SeriesWriteError> {
        let regions = resolve_regions(&start.buffer, &start.requested.regions)?;
        check_layout_matches_stream(&start)?;
        if directory.join(MANIFEST_FILE_NAME).exists() {
            return Err(SeriesWriteError::AlreadyExists {
                directory: directory.to_owned(),
            });
        }
        let directory_place = FilePlace::whole(SeriesFile::Directory);
        fs::create_dir_all(directory).map_err(|source| SeriesWriteError::from_io(directory_place, source))?;

        // Приёмник открываем ДО манифеста: его требование к выравниванию и режим записи входят в манифест
        // (шаг записи кадра известен только после этого).
        let frames = open_frames_sink(&directory.join(FRAMES_FILE_NAME))
            .map_err(|source| SeriesWriteError::from_io(FilePlace::whole(SeriesFile::Frames), source))?;
        let alignment = frames.alignment();
        let manifest = initial_manifest(start, regions, alignment, frames.write_mode());
        let frame_record_bytes = manifest.frame_record_bytes;
        manifest.write_atomically(directory)?;

        let frame_log = create_log(directory, FRAME_LOG_FILE_NAME, SeriesFile::FrameLog)?;
        let gyro_log = create_log(directory, GYRO_FILE_NAME, SeriesFile::Gyro)?;
        Ok(Self {
            directory: directory.to_owned(),
            manifest,
            frames,
            frame_log,
            gyro_log,
            gather_scratch: Vec::new(),
            record_writer: RecordWriter::new(alignment, frame_record_bytes),
            frames_bytes_written: 0,
            poisoned: false,
        })
    }

    /// Манифест в его текущем виде (счётчики растут по ходу записи).
    pub fn manifest(&self) -> &SeriesManifest {
        &self.manifest
    }

    /// Сколько кадров записано.
    pub fn frames_written(&self) -> u64 {
        self.manifest.counters.written
    }

    /// Записывает кадр: вырезает области из буфера камеры, пишет в `frames.bin`, считает CRC
    /// и дописывает строку `written` в журнал. `buffer` — ВЕСЬ буфер камеры.
    pub fn write_frame(&mut self, header: FrameHeader, buffer: &[u8]) -> Result<FrameIndex, SeriesWriteError> {
        self.ensure_healthy()?;
        let expected_bytes = self.manifest.buffer.buffer_bytes;
        if u64::try_from(buffer.len()).ok() != Some(expected_bytes) {
            return Err(SeriesWriteError::BufferLengthMismatch {
                expected_bytes,
                actual_bytes: buffer.len(),
            });
        }
        let outcome = self.write_frame_bytes(buffer);
        let (crc32c, route) = self.poison_on_error(outcome)?;
        self.commit_written_frame(header, crc32c, route)
    }

    /// Готовит подготовщика кадров под раскладку этой серии. Подготовщик не владеет файлами:
    /// его можно отдать другому потоку и готовить ячейки параллельно записи.
    pub fn frame_stager(&self) -> FrameStager {
        FrameStager::new(
            self.manifest.buffer,
            self.manifest.regions.clone(),
            self.manifest.frame_bytes,
            self.manifest.frame_record_bytes,
            self.manifest.record_alignment,
        )
    }

    /// Записывает уже подготовленную ячейку одной записью в `frames.bin` и ТОЛЬКО после успеха дописывает
    /// строку `written`. Ячейка, не подходящая серии, отвергается ошибкой без записи и без отравления
    /// писателя; ошибка самой записи отравляет писатель, как в [`SeriesWriter::write_frame`].
    /// Кадр всегда идёт «через копию» (ячейка — собственный буфер), даже у приёмника без выравнивания.
    pub fn write_staged_frame(
        &mut self,
        header: FrameHeader,
        cell: &StagedFrame,
    ) -> Result<FrameIndex, SeriesWriteError> {
        self.ensure_healthy()?;
        let facts = self.check_cell_fits(cell)?;
        let record_offset = self.frames_bytes_written;
        let written = self
            .frames
            .write_all(cell.record_bytes())
            .map_err(|source| SeriesWriteError::from_io(FilePlace::offset(SeriesFile::Frames, record_offset), source));
        self.poison_on_error(written)?;
        self.commit_written_frame(header, facts.crc32c, RecordRoute::ViaCopy)
    }

    /// Ячейка обязана быть подготовлена и совпадать с шагом, выравниванием и размером кадра серии.
    fn check_cell_fits(&self, cell: &StagedFrame) -> Result<crate::staged_frame::StagedFrameFacts, SeriesWriteError> {
        let reject = |reason: String| Err(SeriesWriteError::StagedFrameRejected { reason });
        let Some(facts) = cell.facts() else {
            return reject("ячейка не подготовлена (пуста или подготовка не удалась)".to_owned());
        };
        if facts.useful_bytes != self.manifest.frame_bytes
            || cell.record_bytes().len() as u64 != self.manifest.frame_record_bytes
        {
            return reject(format!(
                "в ячейке {} полезных / {} Б шаг, серии нужно {} / {}",
                facts.useful_bytes,
                cell.record_bytes().len(),
                self.manifest.frame_bytes,
                self.manifest.frame_record_bytes
            ));
        }
        if !cell.block_bytes().is_multiple_of(self.manifest.record_alignment.max(1)) {
            return reject(format!(
                "выравнивание ячейки {} Б слабее требования приёмника {} Б",
                cell.block_bytes(),
                self.manifest.record_alignment
            ));
        }
        Ok(facts)
    }

    /// Журнал и учёт после того, как байты кадра уже в файле: строка `written`, потом счётчики.
    fn commit_written_frame(
        &mut self,
        header: FrameHeader,
        crc32c: u32,
        route: RecordRoute,
    ) -> Result<FrameIndex, SeriesWriteError> {
        let index = FrameIndex(self.manifest.counters.written);
        let written = WrittenFrame {
            index,
            sequence: header.sequence,
            sensor_timestamp: header.sensor_timestamp,
            // Смещение явное в журнале (= индекс × шаг записи); длина — полезные байты без добивки.
            offset: self.frames_bytes_written,
            length: self.manifest.frame_bytes,
            crc32c,
            capture: header.capture,
        };
        let logged = self.append_event(&FrameEvent::Written(written));
        self.poison_on_error(logged)?;
        // Учёт ведём после успешного журнала: счётчик и смещение описывают то, что можно прочитать.
        self.frames_bytes_written += self.manifest.frame_record_bytes;
        self.manifest.counters.written += 1;
        match route {
            RecordRoute::Direct => self.manifest.frames_io.frames_written_directly += 1,
            RecordRoute::ViaCopy => self.manifest.frames_io.frames_written_via_copy += 1,
        }
        Ok(index)
    }

    /// Записывает пропуск кадра с причиной.
    pub fn record_skip(&mut self, skipped: SkippedFrame) -> Result<(), SeriesWriteError> {
        self.ensure_healthy()?;
        let logged = self.append_event(&FrameEvent::Skipped(skipped));
        self.poison_on_error(logged)?;
        *self.manifest.counters.skipped.entry(skipped.reason).or_insert(0) += 1;
        Ok(())
    }

    /// Записывает прерывание потока камерой.
    pub fn record_interruption(&mut self, interruption: Interruption) -> Result<(), SeriesWriteError> {
        self.ensure_healthy()?;
        let logged = self.append_event(&FrameEvent::Interrupted(interruption));
        self.poison_on_error(logged)?;
        self.manifest.counters.interruptions += 1;
        Ok(())
    }

    /// Дописывает показания гироскопа. Метки обязаны строго расти (и внутри пачки, и от пачки к пачке).
    pub fn append_gyro(&mut self, samples: &[GyroSample]) -> Result<(), SeriesWriteError> {
        self.ensure_healthy()?;
        let mut previous = self.manifest.gyro.last;
        for sample in samples {
            if let Some(previous) = previous.filter(|previous| sample.time <= *previous) {
                return Err(SeriesWriteError::GyroOutOfOrder {
                    previous,
                    got: sample.time,
                });
            }
            previous = Some(sample.time);
        }
        // Пачка собирается в одну строку-буфер и пишется одним вызовом: меньше системных вызовов.
        let mut text = Vec::with_capacity(samples.len() * 96);
        for sample in samples {
            serialize_line(&mut text, sample, SeriesFile::Gyro)?;
        }
        let written = self
            .gyro_log
            .write_all(&text)
            .map_err(|source| SeriesWriteError::from_io(FilePlace::whole(SeriesFile::Gyro), source));
        self.poison_on_error(written)?;
        for sample in samples {
            self.manifest.gyro.observe(sample.time);
        }
        Ok(())
    }

    /// Закрывает серию: сбрасывает на носитель `frames.bin`, `frames.jsonl` и `gyro.jsonl`,
    /// и только потом атомарно переписывает манифест с итогом (и сбрасывает каталог).
    /// Допустимо и после ошибки записи — именно так фиксируется исход «нет места».
    ///
    /// Если сбросить данные не удалось, итог серии — `WriteFailed` (а не «завершена»), он всё
    /// равно записывается в манифест, а ошибка возвращается вызывающему. Сброс хвоста большой
    /// серии занимает до пары секунд (см. [`crate::durable`]).
    pub fn finish(mut self, closing: ClosingFacts) -> Result<SeriesSummary, SeriesWriteError> {
        let durability = self.make_data_durable();
        let mut outcome = outcome_for(&closing.termination, &self.manifest.counters);
        if let Err(error) = &durability
            && !matches!(outcome, SeriesOutcome::OutOfSpace | SeriesOutcome::WriteFailed { .. })
        {
            // Данные могли не дойти до носителя: «завершена» было бы неправдой.
            outcome = SeriesOutcome::WriteFailed {
                message: error.to_string(),
            };
        }
        self.manifest.outcome = outcome;
        self.manifest.end_facts = Some(closing.end_facts);
        self.manifest.counters.reader_pool_exhaustions = closing.reader_pool_exhaustions;
        self.manifest.counters.camera_lost_frames = closing.camera_lost_frames;
        // Правдивый итог пишем в любом случае, даже если данные не сброшены.
        self.manifest.write_atomically(&self.directory)?;
        durability?;
        Ok(SeriesSummary {
            series_id: self.manifest.series_id.clone(),
            outcome: self.manifest.outcome.clone(),
            counters: self.manifest.counters.clone(),
            gyro: self.manifest.gyro,
            frames_bytes_written: self.frames_bytes_written,
            frames_io: Box::new(self.manifest.frames_io.clone()),
        })
    }

    /// Сбрасывает на носитель все три файла данных. Пытается все, при нескольких ошибках
    /// возвращает первую: любая уже делает серию `WriteFailed`.
    fn make_data_durable(&mut self) -> Result<(), SeriesWriteError> {
        let to_error = |file: SeriesFile| move |source| SeriesWriteError::from_io(FilePlace::whole(file), source);
        let frames = flush_and_sync(&mut self.frames).map_err(to_error(SeriesFile::Frames));
        let frame_log = flush_and_sync(&mut self.frame_log).map_err(to_error(SeriesFile::FrameLog));
        let gyro = flush_and_sync(&mut self.gyro_log).map_err(to_error(SeriesFile::Gyro));
        frames.and(frame_log).and(gyro)
    }

    fn ensure_healthy(&self) -> Result<(), SeriesWriteError> {
        if self.poisoned {
            return Err(SeriesWriteError::Poisoned);
        }
        Ok(())
    }

    /// Любая ошибка записи отравляет писатель: дальше писать нельзя.
    fn poison_on_error<T>(&mut self, result: Result<T, SeriesWriteError>) -> Result<T, SeriesWriteError> {
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    /// Пишет кадр-шаг по областям и возвращает CRC32C полезных байт и путь, которым кадр ушёл.
    /// CRC считается по кускам ДО выравнивания: добивка нулями в контрольную сумму не входит.
    fn write_frame_bytes(&mut self, buffer: &[u8]) -> Result<(u32, RecordRoute), SeriesWriteError> {
        let layout = self.manifest.buffer;
        let record_offset = self.frames_bytes_written;
        let to_error = |source| SeriesWriteError::from_io(FilePlace::offset(SeriesFile::Frames, record_offset), source);
        let mut crc = Crc32c::new();
        self.record_writer.begin_record();
        for region in &self.manifest.regions {
            let chunk: &[u8] = match region.contiguous_source_range(&layout) {
                // Область лежит в буфере одним куском: отдаём прямо, без копии.
                Some(range) => &buffer[range],
                None => {
                    region.gather_rows_into(&layout, buffer, &mut self.gather_scratch);
                    &self.gather_scratch
                }
            };
            crc.update(chunk);
            self.record_writer.push(&mut self.frames, chunk).map_err(to_error)?;
        }
        let route = self
            .record_writer
            .finish_record(&mut self.frames, self.manifest.frame_record_bytes)
            .map_err(to_error)?;
        Ok((crc.finalize(), route))
    }

    fn append_event(&mut self, event: &FrameEvent) -> Result<(), SeriesWriteError> {
        let mut line = Vec::with_capacity(512);
        serialize_line(&mut line, event, SeriesFile::FrameLog)?;
        self.frame_log
            .write_all(&line)
            .map_err(|source| SeriesWriteError::from_io(FilePlace::whole(SeriesFile::FrameLog), source))
    }
}

/// JSON-строка с переводом строки в конце.
fn serialize_line(output: &mut Vec<u8>, value: &impl Serialize, file: SeriesFile) -> Result<(), SeriesWriteError> {
    serde_json::to_writer(&mut *output, value).map_err(|source| SeriesWriteError::Serialize {
        place: FilePlace::whole(file),
        source,
    })?;
    output.push(b'\n');
    Ok(())
}

fn create_log(directory: &Path, name: &str, file: SeriesFile) -> Result<File, SeriesWriteError> {
    OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(directory.join(name))
        .map_err(|source| SeriesWriteError::from_io(FilePlace::whole(file), source))
}

/// Раскладка буфера обязана описывать тот же размер и формат, что паспорт потока.
fn check_layout_matches_stream(start: &SeriesStart) -> Result<(), SeriesWriteError> {
    use camera_contract::geometry::PixelSize;
    let layout_size = PixelSize::new(start.buffer.width, start.buffer.height);
    if layout_size != start.stream.buffer_size || start.buffer.format != start.stream.raw_format {
        return Err(crate::layout::LayoutError::DisagreesWithStream {
            layout_size,
            layout_format: start.buffer.format,
            stream_size: start.stream.buffer_size,
            stream_format: start.stream.raw_format,
        }
        .into());
    }
    Ok(())
}

fn initial_manifest(
    start: SeriesStart,
    regions: Vec<FrameRegion>,
    alignment: WriteAlignment,
    write_mode: FramesWriteMode,
) -> SeriesManifest {
    let frame_bytes = frame_bytes(&regions);
    SeriesManifest {
        format: FORMAT_MARKER.to_owned(),
        version: FORMAT_VERSION,
        series_id: start.series_id,
        origin: start.origin,
        requested: start.requested,
        environment: start.environment,
        stream: StreamPassportRecord::from_passport(&start.stream),
        buffer: start.buffer,
        regions,
        frame_bytes,
        record_alignment: alignment.block_bytes(),
        frame_record_bytes: alignment.round_up(frame_bytes),
        frames_io: FramesIoFacts {
            write_mode,
            ..FramesIoFacts::default()
        },
        started: start.started,
        start_facts: start.start_facts,
        end_facts: None,
        outcome: SeriesOutcome::InProgress,
        counters: SeriesCounters::default(),
        gyro: GyroSummary::default(),
    }
}

/// Итог серии из причины завершения и счётчиков: «с пропусками» выводит писатель, а не вызывающий.
fn outcome_for(termination: &SeriesTermination, counters: &SeriesCounters) -> SeriesOutcome {
    match termination {
        SeriesTermination::ReachedRequestedLength if counters.skipped_total() == 0 => SeriesOutcome::Completed,
        SeriesTermination::ReachedRequestedLength => SeriesOutcome::CompletedWithSkips,
        SeriesTermination::OutOfSpace => SeriesOutcome::OutOfSpace,
        SeriesTermination::CameraInterrupted { cause } => SeriesOutcome::CameraInterrupted { cause: cause.clone() },
        SeriesTermination::WriteFailed { message } => SeriesOutcome::WriteFailed {
            message: message.clone(),
        },
        SeriesTermination::Cancelled => SeriesOutcome::Cancelled,
    }
}
