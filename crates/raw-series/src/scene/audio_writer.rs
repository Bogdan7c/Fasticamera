//! Запись звука сцены: байты подряд и индекс блоков.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use shell_contract::clock::BoottimeNanos;

use super::audio_line::{AudioBlock, AudioFormat, AudioGap, AudioLine, AudioTimeSource, AudioTrackSummary};
use super::error::SceneWriteError;
use super::files::{AUDIO_BYTES_FILE_NAME, AUDIO_INDEX_FILE_NAME, ScenePlace};
use super::line_file::{LineFileWriter, create_new_file};
use super::manifest::FileSeal;
use crate::sealed_json::Checksum;

/// Что известно о блоке звука, кроме самих байт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioBlockHeader {
    /// Время первого звукового кадра блока.
    pub time: BoottimeNanos,
    pub time_source: AudioTimeSource,
    /// Звуковых кадров в блоке.
    pub frames: u32,
}

#[derive(Debug)]
pub(super) struct AudioWriter {
    bytes_file: File,
    bytes_written: u64,
    index: LineFileWriter,
    /// Формат, объявленный последней строкой `opened`.
    format: Option<AudioFormat>,
    summary: AudioTrackSummary,
}

impl AudioWriter {
    pub(super) fn create(directory: &Path) -> Result<Self, SceneWriteError> {
        Ok(Self {
            bytes_file: create_new_file(directory, AUDIO_BYTES_FILE_NAME)?,
            bytes_written: 0,
            index: LineFileWriter::create(directory, AUDIO_INDEX_FILE_NAME)?,
            format: None,
            summary: AudioTrackSummary::default(),
        })
    }

    pub(super) fn open_track(&mut self, format: AudioFormat) -> Result<(), SceneWriteError> {
        self.append_line(AudioLine::Opened { format })?;
        self.format = Some(format);
        Ok(())
    }

    /// Сначала байты, потом строка индекса: строка обещает, что байты уже в файле.
    pub(super) fn append_block(&mut self, header: AudioBlockHeader, bytes: &[u8]) -> Result<(), SceneWriteError> {
        let format = self.format.ok_or(SceneWriteError::AudioNotOpened)?;
        let expected_bytes = u64::from(header.frames) * format.bytes_per_frame();
        if bytes.len() as u64 != expected_bytes {
            return Err(SceneWriteError::AudioLengthMismatch {
                expected_bytes,
                actual_bytes: bytes.len(),
            });
        }
        self.bytes_file.write_all(bytes).map_err(|source| {
            SceneWriteError::from_io(ScenePlace::offset(AUDIO_BYTES_FILE_NAME, self.bytes_written), source)
        })?;
        self.append_line(AudioLine::Block(AudioBlock {
            time: header.time,
            time_source: header.time_source,
            frames: header.frames,
            offset: self.bytes_written,
            length: expected_bytes,
            crc32c: Checksum::of(bytes),
        }))?;
        self.bytes_written += expected_bytes;
        Ok(())
    }

    pub(super) fn record_gap(&mut self, gap: AudioGap) -> Result<(), SceneWriteError> {
        self.append_line(AudioLine::Gap(gap))
    }

    fn append_line(&mut self, line: AudioLine) -> Result<(), SceneWriteError> {
        let lines = [line];
        self.index.append(&lines)?;
        self.summary.observe(&lines[0]);
        Ok(())
    }

    pub(super) fn summary(&self) -> AudioTrackSummary {
        self.summary
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        let bytes = self.bytes_file.sync_all();
        let index = self.index.sync();
        bytes.and(index)
    }

    /// Печать индекса; байты звука проверяются суммами блоков.
    pub(super) fn index_seal(&self) -> FileSeal {
        self.index.file_seal()
    }
}
