//! Запись `frames.bin` мимо кэша ядра на настоящем накопителе и на подставном «как `O_DIRECT`».
//!
//! На ПК `O_DIRECT` может быть недоступен (например, в `tmpfs`), поэтому тесты настоящего накопителя
//! не требуют конкретного режима: они сверяют, что манифест правдиво описывает выбранный режим, а байты
//! на диске побайтно равны кадрам камеры в ЛЮБОМ режиме. Подставной накопитель с проверкой кратности
//! (как у ядра) прогоняет весь рекордер на пути «выровненная запись» независимо от файловой системы.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::*;
use raw_series::{DurableWrite, FramesWriteMode, SeriesOrigin, SeriesOutcome, WriteAlignment, verify};
use raw_series_recorder::{
    BeginOutcome, DIRECT_IO_BLOCK_BYTES, FileFramesStorage, FramesStoragePort, RegionPlan, SeriesRequest, SeriesResult,
    SeriesTarget,
};

const FRAMES: u32 = 12;

fn request() -> SeriesRequest {
    SeriesRequest {
        origin: SeriesOrigin::Shutter,
        target: SeriesTarget::ByFrames(NonZeroU32::new(FRAMES).expect("кадров больше нуля")),
        regions: RegionPlan::FullFrame,
    }
}

/// Приёмник «как `O_DIRECT`»: отвергает запись, если адрес, длина или смещение не кратны блоку.
struct BlockCheckingStorage;

struct BlockCheckingFile {
    file: fs::File,
    position: u64,
}

impl Write for BlockCheckingFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let block = DIRECT_IO_BLOCK_BYTES.get();
        let aligned = (bytes.as_ptr() as usize).is_multiple_of(block)
            && bytes.len().is_multiple_of(block)
            && self.position.is_multiple_of(block as u64);
        if !aligned {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        self.file.write_all(bytes)?;
        self.position += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl DurableWrite for BlockCheckingFile {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn alignment(&self) -> WriteAlignment {
        WriteAlignment::Block(DIRECT_IO_BLOCK_BYTES)
    }

    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::Direct
    }
}

impl FramesStoragePort for BlockCheckingStorage {
    fn open_frames_sink(&self, path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
        Ok(Box::new(BlockCheckingFile {
            file: fs::File::create_new(path)?,
            position: 0,
        }))
    }
}

/// Прогоняет серию через рекордер на `storage` и проверяет, что каждый кадр на диске — кадр камеры.
fn record_and_read_back(
    label: &str,
    storage: Arc<dyn FramesStoragePort>,
    base_directory: Option<PathBuf>,
) -> (raw_series::SeriesSummary, Vec<u8>) {
    let rig = Rig::with_options(
        label,
        RigOptions {
            storage,
            base_directory,
            ..RigOptions::default()
        },
    );
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request()) else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(400);
    let (last, mut reader) = rig.finished_series();
    let SeriesResult::Closed(summary) = last.result.clone() else {
        panic!("манифест не закрыт: {:?}", last.result);
    };
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    assert_eq!(summary.counters.written, u64::from(FRAMES));
    for index in 0..u64::from(FRAMES) {
        let frame = Rig::read_frame(&mut reader, index);
        let camera_frame = frame_of(frame.passport.sensor_timestamp);
        assert_eq!(
            frame.regions[0].bytes,
            bytes_of_frame(camera_frame),
            "кадр {index} побайтно"
        );
    }
    assert!(verify(&last.directory).expect("проверка").is_usable());
    let raw = fs::read(last.directory.join("frames.bin")).expect("frames.bin");
    rig.assert_no_leaked_leases();
    (*summary, raw)
}

#[test]
fn recorder_on_block_checking_storage_writes_padded_aligned_records() {
    let (summary, raw) = record_and_read_back("direct-fake", Arc::new(BlockCheckingStorage), None);
    // Буфер стенда 4608 Б (96 × 48) — не кратен блоку: шаг записи 8192 Б, хвост добит нулями.
    let record = 8192usize;
    assert_eq!(raw.len(), FRAMES as usize * record);
    for index in 0..FRAMES as usize {
        let padding = &raw[index * record + BUFFER_BYTES..(index + 1) * record];
        assert!(padding.iter().all(|byte| *byte == 0), "добивка кадра {index} — нули");
    }
    assert_eq!(summary.frames_io.write_mode, FramesWriteMode::Direct);
    // Для выровненного приёмника кадр всегда идёт через собственный буфер: прямых записей нет.
    assert_eq!(summary.frames_io.frames_written_directly, 0);
    assert_eq!(summary.frames_io.frames_written_via_copy, u64::from(FRAMES));
}

#[test]
fn real_file_storage_manifest_describes_the_mode_it_really_used() {
    // Серия лежит внутри `target` (настоящая файловая система проекта), а не в `/tmp`: там бывает `tmpfs`,
    // который `O_DIRECT` принимает, но ничего не проверяет.
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let (summary, raw) = record_and_read_back("direct-real", Arc::new(FileFramesStorage), Some(base));
    match &summary.frames_io.write_mode {
        FramesWriteMode::Direct => {
            assert_eq!(raw.len(), FRAMES as usize * 8192, "прямая запись: шаг кратен блоку");
        }
        FramesWriteMode::Buffered { reason } => {
            assert!(!reason.is_empty(), "запасной путь обязан назвать причину");
            assert_eq!(raw.len(), FRAMES as usize * BUFFER_BYTES, "запасной путь: без добивки");
        }
    }
}
