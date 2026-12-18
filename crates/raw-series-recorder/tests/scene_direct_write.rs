//! Запись файла кадров мимо кэша ядра: на подставном накопителе «как `O_DIRECT`» (строгая проверка кратности)
//! и на настоящем накопителе. Байты на диске — кадры камеры в ЛЮБОМ режиме.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::*;
use raw_series::scene::SceneStream;
use raw_series::{DurableWrite, FramesWriteMode, WriteAlignment};
use raw_series_recorder::{DIRECT_IO_BLOCK_BYTES, FileFramesStorage, FramesStoragePort};

const FRAMES: usize = 12;
/// Шаг записи при прямой записи: буфер стенда (4608 Б) округлён вверх до блока.
const DIRECT_RECORD_BYTES: usize = 8192;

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

/// Снимает сцену из `FRAMES` кадров на `storage`, сверяет каждый кадр с камерой и отдаёт сырой файл кадров.
fn record_and_read_back(label: &str, storage: Arc<dyn FramesStoragePort>, base_directory: Option<PathBuf>) -> Vec<u8> {
    let rig = SceneRig::with_options(
        label,
        RigOptions {
            storage,
            base_directory,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-direct");
    let directory = run.directory.clone();
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + FRAMES as u64);
    wait_for("кадры записаны", || {
        run.scene.snapshot().main.frames_written == FRAMES as u64
    });
    let finished = rig.stop_and_finish(run, raw_series_recorder::StopReason::ByUser);
    rig.assert_no_leaked_leases();

    finished.assert_verifies();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(sequences, (boundary.0..boundary.0 + FRAMES as u64).collect::<Vec<_>>());
    for (index, sequence) in sequences.iter().enumerate() {
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index as u64),
            rig.main.bytes_of(*sequence),
            "кадр {index} побайтно"
        );
    }
    let frames_file = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".frames.bin"))
        .expect("файл кадров");
    fs::read(frames_file).expect("прочитать файл кадров")
}

#[test]
fn block_checking_storage_gets_only_aligned_writes_and_padded_records() {
    let raw = record_and_read_back("direct-fake", Arc::new(BlockCheckingStorage), None);

    assert_eq!(
        raw.len(),
        FRAMES * DIRECT_RECORD_BYTES,
        "шаг записи кратен блоку, ни одна запись не отвергнута"
    );
    for index in 0..FRAMES {
        let padding = &raw[index * DIRECT_RECORD_BYTES + BUFFER_BYTES..(index + 1) * DIRECT_RECORD_BYTES];
        assert!(padding.iter().all(|byte| *byte == 0), "добивка кадра {index} — нули");
    }
}

#[test]
fn real_file_storage_writes_the_mode_it_really_used_and_the_frames_intact() {
    // Сцена лежит внутри `target` (настоящая файловая система проекта), а не в `/tmp`: там бывает `tmpfs`.
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let raw = record_and_read_back("direct-real", Arc::new(FileFramesStorage), Some(base));

    // Режим на ПК зависит от файловой системы: либо прямая запись с добивкой, либо обычная без неё.
    let direct = raw.len() == FRAMES * DIRECT_RECORD_BYTES;
    let buffered = raw.len() == FRAMES * BUFFER_BYTES;
    assert!(
        direct || buffered,
        "размер файла кадров {} не отвечает ни одному режиму",
        raw.len()
    );
}
