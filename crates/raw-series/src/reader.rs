//! Чтение серии: `SeriesReader` открывает каталог, проверяет журнал и отдаёт кадры.
//!
//! Читатель строгий: битая или обрезанная строка журнала, кадр без байт в `frames.bin` или
//! неверная CRC — это ошибка с местом ([`SeriesReadError`]), а не «лучшее из возможного».
//! Исключение осознанное: серия без итога (`InProgress`) читается, а читатель называет её
//! [`SeriesCompletion::AbandonedWithoutOutcome`] — оборванная запись ценна, терять её нельзя.
//! У такой серии процесс могли убить посреди записи строки, поэтому её последняя НЕЗАВЕРШЁННАЯ
//! строка журнала или гироскопа (нет `\n` в конце) отбрасывается с предупреждением
//! ([`SeriesReader::warnings`]), а кадр, на который она указывала, считается не записанным.
//! У серии с итогом обрезанная строка — по-прежнему ошибка с местом.

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_contract::frame_passport::{RawFramePassport, StreamPassport};
use camera_contract::geometry::PixelRect;
use serde::Serialize;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::GyroSample;

use crate::crc32c::crc32c;
use crate::error::SeriesReadError;
use crate::events::{FrameEvent, FrameIndex, Interruption, SkippedFrame, WrittenFrame};
use crate::gyro::{GyroPolicy, GyroSlice, slice_between};
use crate::layout::RegionKind;
use crate::manifest::{SeriesManifest, SeriesOutcome};
use crate::place::{FRAME_LOG_FILE_NAME, FRAMES_FILE_NAME, FilePlace, GYRO_FILE_NAME, SeriesFile};

/// Закрыта ли серия.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesCompletion {
    /// Серию закрыли: исход записан в манифест.
    Finished(SeriesOutcome),
    /// В манифесте остался `InProgress`: запись оборвана без итога (убито приложение, питание).
    AbandonedWithoutOutcome,
}

/// Что читатель отбросил или заметил при чтении, не отказываясь открыть серию.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "warning")]
pub enum ReaderWarning {
    /// Последняя строка файла оборвана (нет `\n`) у серии без итога: отброшена.
    UnfinishedLastLineDropped {
        /// Имя файла (`frames.jsonl` или `gyro.jsonl`).
        file: &'static str,
        /// Номер отброшенной строки (с 1).
        line: u64,
        /// Сколько байт отброшено.
        bytes: u64,
    },
}

/// Область кадра, прочитанная из файла.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRegion {
    pub name: String,
    pub kind: RegionKind,
    /// Прямоугольник в пикселях буфера камеры.
    pub rect: PixelRect,
    /// Шаг строки сохранённых байт: для «всего кадра» — stride буфера, для вырезки — плотный.
    /// Передаётся приёмнику ISP как `row_stride_bytes` без пересчёта.
    pub row_stride_bytes: u32,
    /// Сколько строк в `bytes`.
    pub rows: u32,
    /// Байты области: `row_stride_bytes × rows`.
    pub bytes: Vec<u8>,
}

/// Кадр, прочитанный из серии.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedFrame {
    pub index: FrameIndex,
    /// Паспорт «как видел бы ISP»: поток из манифеста плюс запись кадра.
    pub passport: RawFramePassport,
    /// Области в порядке манифеста.
    pub regions: Vec<RecordedRegion>,
}

impl RecordedFrame {
    /// Область по имени.
    pub fn region(&self, name: &str) -> Option<&RecordedRegion> {
        self.regions.iter().find(|region| region.name == name)
    }
}

/// Читатель серии.
#[derive(Debug)]
pub struct SeriesReader {
    directory: PathBuf,
    manifest: SeriesManifest,
    stream: Arc<StreamPassport>,
    written: Vec<WrittenFrame>,
    skipped: Vec<SkippedFrame>,
    interruptions: Vec<Interruption>,
    frames_file: File,
    /// Показания гироскопа читаются при первом обращении.
    gyro_samples: Option<Vec<GyroSample>>,
    /// Что отброшено при чтении (растёт и при ленивом чтении гироскопа).
    warnings: Vec<ReaderWarning>,
}

impl SeriesReader {
    /// Открывает каталог серии: манифест и журнал разбираются целиком, байты кадров — по требованию.
    pub fn open(directory: &Path) -> Result<Self, SeriesReadError> {
        let manifest = SeriesManifest::read_from(directory)?;
        let stream = Arc::new(
            manifest
                .stream
                .clone()
                .into_passport()
                .map_err(|error| SeriesReadError::Malformed {
                    place: FilePlace::whole(SeriesFile::Manifest),
                    message: format!("калибровка виньетирования в паспорте потока: {error}"),
                })?,
        );
        let frames_path = directory.join(FRAMES_FILE_NAME);
        let frames_file = File::open(&frames_path).map_err(|source| SeriesReadError::Io {
            place: FilePlace::whole(SeriesFile::Frames),
            source,
        })?;
        let mut reader = Self {
            directory: directory.to_owned(),
            manifest,
            stream,
            written: Vec::new(),
            skipped: Vec::new(),
            interruptions: Vec::new(),
            frames_file,
            gyro_samples: None,
            warnings: Vec::new(),
        };
        reader.load_frame_log()?;
        Ok(reader)
    }

    pub fn manifest(&self) -> &SeriesManifest {
        &self.manifest
    }

    /// Закрыта ли серия или оборвана.
    pub fn completion(&self) -> SeriesCompletion {
        match &self.manifest.outcome {
            SeriesOutcome::InProgress => SeriesCompletion::AbandonedWithoutOutcome,
            outcome => SeriesCompletion::Finished(outcome.clone()),
        }
    }

    /// Что читатель отбросил при чтении (например, оборванную последнюю строку журнала).
    /// Предупреждение по гироскопу появляется после первого чтения гироскопа.
    pub fn warnings(&self) -> &[ReaderWarning] {
        &self.warnings
    }

    /// Записи записанных кадров (по порядку индексов).
    pub fn written_frames(&self) -> &[WrittenFrame] {
        &self.written
    }

    pub fn skipped_frames(&self) -> &[SkippedFrame] {
        &self.skipped
    }

    pub fn interruptions(&self) -> &[Interruption] {
        &self.interruptions
    }

    /// Сколько байт сейчас в `frames.bin` (для поиска хвоста после оборванной записи).
    pub fn frames_file_len(&self) -> Result<u64, SeriesReadError> {
        self.frames_file
            .metadata()
            .map(|metadata| metadata.len())
            .map_err(|source| SeriesReadError::Io {
                place: FilePlace::whole(SeriesFile::Frames),
                source,
            })
    }

    /// Читает кадр целиком: проверяет CRC, собирает паспорт и области.
    pub fn read_frame(&mut self, index: FrameIndex) -> Result<RecordedFrame, SeriesReadError> {
        let mut bytes = Vec::new();
        let record = self.read_checked_frame_bytes(index, &mut bytes)?;
        let regions = self.split_into_regions(&bytes);
        Ok(RecordedFrame {
            index,
            passport: RawFramePassport {
                stream: Arc::clone(&self.stream),
                sequence: record.sequence,
                sensor_timestamp: record.sensor_timestamp,
                capture: record.capture,
            },
            regions,
        })
    }

    /// Проверяет байты кадра по CRC, не собирая области (быстрая проверка серии).
    pub fn verify_frame_crc(&mut self, index: FrameIndex, scratch: &mut Vec<u8>) -> Result<(), SeriesReadError> {
        self.read_checked_frame_bytes(index, scratch).map(|_| ())
    }

    /// Показания гироскопа в `[from, to]` и покрытие интервала.
    pub fn gyro_between(
        &mut self,
        from: BoottimeNanos,
        to: BoottimeNanos,
        policy: GyroPolicy,
    ) -> Result<GyroSlice, SeriesReadError> {
        if self.gyro_samples.is_none() {
            let samples = self.load_gyro()?;
            self.gyro_samples = Some(samples);
        }
        let samples = self.gyro_samples.as_deref().unwrap_or_default();
        Ok(slice_between(samples, from, to, policy))
    }

    fn read_checked_frame_bytes(
        &mut self,
        index: FrameIndex,
        bytes: &mut Vec<u8>,
    ) -> Result<WrittenFrame, SeriesReadError> {
        let record = usize::try_from(index.0)
            .ok()
            .and_then(|position| self.written.get(position))
            .copied()
            .ok_or(SeriesReadError::FrameOutOfRange {
                requested: index,
                written: self.written.len() as u64,
            })?;
        let place = FilePlace::offset(SeriesFile::Frames, record.offset);
        let length = usize::try_from(record.length).map_err(|_| SeriesReadError::Malformed {
            place,
            message: "длина кадра не помещается в память".to_owned(),
        })?;
        self.frames_file
            .seek(SeekFrom::Start(record.offset))
            .map_err(|source| SeriesReadError::Io { place, source })?;
        bytes.clear();
        bytes.resize(length, 0);
        self.frames_file
            .read_exact(bytes)
            .map_err(|source| match source.kind() {
                ErrorKind::UnexpectedEof => SeriesReadError::FramesTruncated {
                    frame: index,
                    place,
                    needed_bytes: record.length,
                },
                _ => SeriesReadError::Io { place, source },
            })?;
        let actual = crc32c(bytes);
        if actual != record.crc32c {
            return Err(SeriesReadError::CrcMismatch {
                frame: index,
                expected: record.crc32c,
                actual,
            });
        }
        Ok(record)
    }

    fn split_into_regions(&self, frame_bytes: &[u8]) -> Vec<RecordedRegion> {
        let mut offset = 0usize;
        let mut regions = Vec::with_capacity(self.manifest.regions.len());
        for region in &self.manifest.regions {
            // Длины областей в сумме равны длине кадра: это проверено при открытии (`length == frame_bytes`).
            let length = region.bytes_per_frame as usize;
            regions.push(RecordedRegion {
                name: region.name.clone(),
                kind: region.kind,
                rect: region.rect,
                row_stride_bytes: region.stored_row_bytes,
                rows: region.stored_rows,
                bytes: frame_bytes[offset..offset + length].to_vec(),
            });
            offset += length;
        }
        regions
    }

    fn load_frame_log(&mut self) -> Result<(), SeriesReadError> {
        let lines = self.read_text_lines(FRAME_LOG_FILE_NAME, SeriesFile::FrameLog)?;
        for (line_number, text) in lines {
            let place = FilePlace::line(SeriesFile::FrameLog, line_number);
            let event: FrameEvent = parse_line(&text, place)?;
            match event {
                FrameEvent::Written(frame) => self.accept_written(frame, place)?,
                FrameEvent::Skipped(skipped) => self.skipped.push(skipped),
                FrameEvent::Interrupted(interruption) => self.interruptions.push(interruption),
            }
        }
        Ok(())
    }

    /// Строки текстового файла серии `(номер с 1, текст)`. У серии без итога незавершённая
    /// последняя строка (нет `\n`) отбрасывается с предупреждением; у серии с итогом остаётся
    /// в списке и при разборе даёт ошибку с местом.
    fn read_text_lines(&mut self, name: &'static str, file: SeriesFile) -> Result<Vec<(u64, String)>, SeriesReadError> {
        let bytes = std::fs::read(self.directory.join(name)).map_err(|source| SeriesReadError::Io {
            place: FilePlace::whole(file),
            source,
        })?;
        let finished_len = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |position| position + 1);
        let has_unfinished_tail = finished_len < bytes.len();
        let abandoned = self.manifest.outcome == SeriesOutcome::InProgress;
        let kept_len = if has_unfinished_tail && abandoned {
            let complete_lines = bytes[..finished_len].iter().filter(|byte| **byte == b'\n').count() as u64;
            self.warnings.push(ReaderWarning::UnfinishedLastLineDropped {
                file: name,
                line: complete_lines + 1,
                bytes: (bytes.len() - finished_len) as u64,
            });
            finished_len
        } else {
            bytes.len()
        };
        let text = std::str::from_utf8(&bytes[..kept_len]).map_err(|error| SeriesReadError::Malformed {
            place: FilePlace::whole(file),
            message: format!("не UTF-8: {error}"),
        })?;
        Ok(text
            .lines()
            .enumerate()
            .map(|(position, line)| (position as u64 + 1, line.to_owned()))
            .collect())
    }

    /// Журнал обязан быть согласован с манифестом: индексы подряд, длина кадра как в манифесте.
    fn accept_written(&mut self, frame: WrittenFrame, place: FilePlace) -> Result<(), SeriesReadError> {
        let expected_index = self.written.len() as u64;
        let expected_offset = expected_index * self.manifest.frame_record_bytes;
        let problem = if frame.index.0 != expected_index {
            Some(format!("индекс кадра {}, ждали {expected_index}", frame.index.0))
        } else if frame.length != self.manifest.frame_bytes {
            Some(format!(
                "длина кадра {} Б, по манифесту {} Б",
                frame.length, self.manifest.frame_bytes
            ))
        } else if frame.offset != expected_offset {
            Some(format!("смещение кадра {}, ждали {expected_offset}", frame.offset))
        } else {
            None
        };
        if let Some(message) = problem {
            return Err(SeriesReadError::Inconsistent {
                series: self.manifest.series_id.0.clone(),
                place,
                message,
            });
        }
        self.written.push(frame);
        Ok(())
    }

    fn load_gyro(&mut self) -> Result<Vec<GyroSample>, SeriesReadError> {
        let lines = self.read_text_lines(GYRO_FILE_NAME, SeriesFile::Gyro)?;
        let mut samples: Vec<GyroSample> = Vec::new();
        for (line_number, text) in lines {
            let place = FilePlace::line(SeriesFile::Gyro, line_number);
            let sample: GyroSample = parse_line(&text, place)?;
            if samples.last().is_some_and(|previous| sample.time <= previous.time) {
                return Err(SeriesReadError::Inconsistent {
                    series: self.manifest.series_id.0.clone(),
                    place,
                    message: "метка времени гироскопа не растёт".to_owned(),
                });
            }
            samples.push(sample);
        }
        Ok(samples)
    }
}

/// Разбирает одну JSON-строку; ошибка называет файл и строку, обрезанная строка — отдельным словом.
fn parse_line<T: serde::de::DeserializeOwned>(text: &str, place: FilePlace) -> Result<T, SeriesReadError> {
    serde_json::from_str(text).map_err(|error| {
        let truncated = if error.is_eof() {
            " (строка обрезана)"
        } else {
            ""
        };
        SeriesReadError::Malformed {
            place,
            message: format!("{error}{truncated}"),
        }
    })
}
