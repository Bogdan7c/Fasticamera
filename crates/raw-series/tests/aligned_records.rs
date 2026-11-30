//! Запись кадров для приёмника с требованием выравнивания (`O_DIRECT`): шаг записи, добивка нулями,
//! одна запись на кадр из собственного буфера писателя.
//!
//! Подставной приёмник [`BlockCheckingSink`] ведёт себя как ядро с `O_DIRECT`: отвергает запись, если
//! адрес буфера, длина или смещение в файле не кратны 4096, а также (как ядро на dma-buf камеры,
//! `EFAULT`) запись из памяти буфера источника. Тесты работают на любой файловой системе
//! (в том числе там, где настоящий `O_DIRECT` недоступен).

// В тестах падение (`expect`) и есть способ сообщить о провале, в том числе во вспомогательных функциях.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};

use camera_contract::raw_format::RawFormat;
use common::*;
use raw_series::manifest::ManifestReadError;
use raw_series::verify::VerifyProblem;
use raw_series::{
    BufferLayout, CameraLostFrames, ClosingFacts, DurableWrite, FrameIndex, FramesWriteMode, RegionRequest,
    SeriesManifest, SeriesOutcome, SeriesReadError, SeriesReader, SeriesStart, SeriesSummary, SeriesTermination,
    SeriesWriter, WriteAlignment, verify,
};

const BLOCK: usize = 4096;

/// Что видел приёмник: каждая принятая запись `(адрес % блок, длина, смещение в файле)` и адрес начала.
#[derive(Debug, Default)]
struct SinkJournal {
    writes: Vec<RecordedWrite>,
}

#[derive(Debug, Clone, Copy)]
struct RecordedWrite {
    address: usize,
    len: usize,
    file_offset: u64,
}

/// Приёмник «как `O_DIRECT`»: реальный файл + проверка кратности каждой записи.
struct BlockCheckingSink {
    file: fs::File,
    position: u64,
    journal: Arc<Mutex<SinkJournal>>,
    /// Память «камеры» (адрес, длина): запись из неё ядро отвергает с `EFAULT` (dma-buf не закрепить).
    camera_memory: Vec<(usize, usize)>,
}

impl Write for BlockCheckingSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let address = bytes.as_ptr() as usize;
        let from_camera_memory = self
            .camera_memory
            .iter()
            .any(|&(start, len)| address < start + len && start < address + bytes.len());
        if from_camera_memory {
            // Так отвечает ядро на `O_DIRECT` из маппинга `AHardwareBuffer_lock`: Bad address.
            return Err(io::Error::from_raw_os_error(14));
        }
        let offset_ok = self.position.is_multiple_of(BLOCK as u64);
        if !address.is_multiple_of(BLOCK) || !bytes.len().is_multiple_of(BLOCK) || !offset_ok {
            // Так отвечает ядро на нарушение требований `O_DIRECT`.
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        self.journal.lock().unwrap().writes.push(RecordedWrite {
            address,
            len: bytes.len(),
            file_offset: self.position,
        });
        self.file.write_all(bytes)?;
        self.position += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl DurableWrite for BlockCheckingSink {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn alignment(&self) -> WriteAlignment {
        WriteAlignment::Block(NonZeroUsize::new(BLOCK).expect("блок не ноль"))
    }

    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::Direct
    }
}

/// Буфер кадра с заданным остатком адреса по модулю блока (0 = как у выровненного буфера камеры).
struct PlacedBytes {
    storage: Vec<u8>,
    start: usize,
    len: usize,
}

impl PlacedBytes {
    fn new(content: &[u8], address_remainder: usize) -> Self {
        let mut storage = vec![0u8; content.len() + 2 * BLOCK];
        let misalignment = storage.as_ptr() as usize % BLOCK;
        let aligned_start = if misalignment == 0 { 0 } else { BLOCK - misalignment };
        let start = aligned_start + address_remainder;
        storage[start..start + content.len()].copy_from_slice(content);
        Self {
            storage,
            start,
            len: content.len(),
        }
    }

    fn bytes(&self) -> &[u8] {
        &self.storage[self.start..self.start + self.len]
    }
}

/// Детерминированное содержимое кадра: зависит от номера кадра и позиции.
fn pattern(len: usize, frame: u64) -> Vec<u8> {
    (0..len)
        .map(|position| {
            (position as u8)
                .wrapping_mul(13)
                .wrapping_add((position >> 8) as u8)
                .wrapping_add((frame as u8).wrapping_mul(29))
                .wrapping_add(1)
        })
        .collect()
}

/// «Главная» камера в уменьшенном виде: stride 5120 (4096 px), 8 строк = 40 960 Б — ровно 10 блоков.
fn main_camera_layout() -> BufferLayout {
    BufferLayout {
        format: RawFormat::Raw10,
        width: 4096,
        height: 8,
        row_stride_bytes: 5120,
        buffer_bytes: 5120 * 8,
    }
}

/// «Ширик» в уменьшенном виде: stride 5040 (4000 px), 6 строк = 30 240 Б — НЕ кратно блоку (7,38 блока).
fn wide_camera_layout() -> BufferLayout {
    BufferLayout {
        format: RawFormat::Raw10,
        width: 4000,
        height: 6,
        row_stride_bytes: 5040,
        buffer_bytes: 5040 * 6,
    }
}

fn start_for(layout: BufferLayout, regions: Vec<RegionRequest>, series_id: &str) -> SeriesStart {
    let mut start = start_with(stream_passport(not_calibrated()), regions, series_id);
    let mut stream = (*start.stream).clone();
    stream.buffer_size = camera_contract::geometry::PixelSize::new(layout.width, layout.height);
    stream.valid_area.size = stream.buffer_size;
    start.stream = Arc::new(stream);
    start.buffer = layout;
    start
}

/// Одна вырезка 8×4 px со смещением (4, 2): 4 строки по 10 байт, не лежит в буфере одним куском.
fn small_crop() -> RegionRequest {
    RegionRequest::crop(
        "center",
        camera_contract::geometry::PixelRect {
            left: 4,
            top: 2,
            size: camera_contract::geometry::PixelSize::new(8, 4),
        },
    )
}

fn expected_crop(buffer: &[u8], stride: usize) -> Vec<u8> {
    let mut expected = Vec::new();
    for row in 2..6usize {
        let from = row * stride + 5; // left = 4 px → 5 байт
        expected.extend_from_slice(&buffer[from..from + 10]); // 8 px → 10 байт
    }
    expected
}

struct Recorded {
    summary: SeriesSummary,
    journal: Arc<Mutex<SinkJournal>>,
}

/// Пишет кадры (`sources[i]` — буфер i-го кадра) на проверяющий приёмник и закрывает серию.
fn record_series(dir: &Path, start: SeriesStart, sources: &[&[u8]]) -> Recorded {
    let journal = Arc::new(Mutex::new(SinkJournal::default()));
    let journal_for_sink = Arc::clone(&journal);
    let camera_memory: Vec<(usize, usize)> = sources
        .iter()
        .map(|source| (source.as_ptr() as usize, source.len()))
        .collect();
    let mut writer = SeriesWriter::create_with_frames_sink(dir, start, move |path| {
        Ok(BlockCheckingSink {
            file: fs::File::create_new(path)?,
            position: 0,
            journal: journal_for_sink,
            camera_memory,
        })
    })
    .expect("создать серию");
    for (index, source) in sources.iter().enumerate() {
        writer
            .write_frame(header_for(index as u64), source)
            .expect("кадр принят приёмником с проверкой выравнивания");
    }
    let summary = writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: CameraLostFrames::Counted(0),
        })
        .expect("закрыть");
    Recorded { summary, journal }
}

#[test]
fn main_camera_frame_is_copied_and_written_in_one_record() {
    let dir = TestDir::new("aligned-main");
    let contents: Vec<Vec<u8>> = (0..3).map(|frame| pattern(40_960, frame)).collect();
    let placed: Vec<PlacedBytes> = contents.iter().map(|content| PlacedBytes::new(content, 0)).collect();
    let sources: Vec<&[u8]> = placed.iter().map(PlacedBytes::bytes).collect();
    let start = start_for(
        main_camera_layout(),
        vec![RegionRequest::whole_buffer("full")],
        "aligned-main",
    );

    let recorded = record_series(&dir.series_dir(), start, &sources);

    // Каждый кадр — РОВНО одна запись длиной в шаг, из собственного выровненного буфера (не из камеры).
    let journal = recorded.journal.lock().unwrap();
    assert_eq!(journal.writes.len(), 3);
    for (index, write) in journal.writes.iter().enumerate() {
        assert_ne!(
            write.address,
            sources[index].as_ptr() as usize,
            "адрес записи — своя копия, не буфер камеры"
        );
        assert_eq!(write.address % BLOCK, 0, "адрес кратен блоку");
        assert_eq!((write.len, write.file_offset), (40_960, 40_960 * index as u64));
    }
    assert_eq!(recorded.summary.frames_io.frames_written_directly, 0);
    assert_eq!(recorded.summary.frames_io.frames_written_via_copy, 3);
    assert_eq!(recorded.summary.frames_io.write_mode, FramesWriteMode::Direct);
    assert_eq!(recorded.summary.frames_bytes_written, 3 * 40_960);

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("читается");
    assert_eq!(reader.manifest().record_alignment, BLOCK as u64);
    assert_eq!(reader.manifest().frame_record_bytes, 40_960);
    for (index, content) in contents.iter().enumerate() {
        let frame = reader.read_frame(FrameIndex(index as u64)).expect("кадр");
        assert_eq!(&frame.region("full").expect("full").bytes, content);
    }
    assert!(verify(&dir.series_dir()).expect("проверка").is_usable());
}

#[test]
fn wide_camera_frame_not_multiple_of_block_is_padded_with_zeros_in_one_record() {
    let dir = TestDir::new("aligned-wide");
    let contents: Vec<Vec<u8>> = (0..3).map(|frame| pattern(30_240, frame)).collect();
    let placed: Vec<PlacedBytes> = contents.iter().map(|content| PlacedBytes::new(content, 0)).collect();
    let sources: Vec<&[u8]> = placed.iter().map(PlacedBytes::bytes).collect();
    let start = start_for(
        wide_camera_layout(),
        vec![RegionRequest::whole_buffer("full")],
        "aligned-wide",
    );

    let recorded = record_series(&dir.series_dir(), start, &sources);

    // Шаг 32 768 Б (8 блоков): вся запись одна, хвост 2528 Б добит нулями в собственном буфере.
    let journal = recorded.journal.lock().unwrap();
    assert_eq!(journal.writes.len(), 3, "одна запись на кадр");
    for (index, write) in journal.writes.iter().enumerate() {
        assert_ne!(write.address, sources[index].as_ptr() as usize, "своя копия");
        assert_eq!(write.address % BLOCK, 0);
        assert_eq!((write.len, write.file_offset), (32_768, 32_768 * index as u64));
    }
    assert_eq!(recorded.summary.frames_io.frames_written_directly, 0);
    assert_eq!(recorded.summary.frames_io.frames_written_via_copy, 3);

    let manifest = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    assert_eq!((manifest.frame_bytes, manifest.frame_record_bytes), (30_240, 32_768));
    let raw = fs::read(dir.series_dir().join("frames.bin")).expect("frames.bin");
    assert_eq!(raw.len(), 3 * 32_768, "каждый кадр занимает целое число блоков");
    for (index, content) in contents.iter().enumerate() {
        let record = &raw[index * 32_768..(index + 1) * 32_768];
        assert_eq!(&record[..30_240], content.as_slice(), "полезные байты побайтно");
        assert!(record[30_240..].iter().all(|byte| *byte == 0), "добивка — нули");
    }
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("читается");
    for (index, content) in contents.iter().enumerate() {
        let frame = reader
            .read_frame(FrameIndex(index as u64))
            .expect("CRC по полезным байтам сходится");
        assert_eq!(&frame.region("full").expect("full").bytes, content);
    }
    assert_eq!(
        reader.written_frames()[1].offset,
        32_768,
        "смещение в журнале — индекс × шаг"
    );
    assert!(verify(&dir.series_dir()).expect("проверка").is_usable());
}

#[test]
fn crop_regions_are_gathered_and_padded_after_the_whole_buffer() {
    let dir = TestDir::new("aligned-crop");
    let regions = || vec![RegionRequest::whole_buffer("full"), small_crop()];
    for (label, layout, frame_len, stride) in [
        ("main", main_camera_layout(), 40_960usize, 5120usize),
        ("wide", wide_camera_layout(), 30_240, 5040),
    ] {
        let series_dir = dir.path().join(label);
        let content = pattern(frame_len, 7);
        let placed = PlacedBytes::new(&content, 0);
        let recorded = record_series(
            &series_dir,
            start_for(layout, regions(), label),
            &[placed.bytes(), placed.bytes()],
        );
        assert_eq!(
            recorded.summary.frames_io.frames_written_via_copy, 2,
            "{label}: оба кадра прошли через собственный буфер"
        );
        assert_eq!(
            recorded.journal.lock().unwrap().writes.len(),
            2,
            "{label}: кадр с вырезкой — по одной записи на кадр"
        );

        let mut reader = SeriesReader::open(&series_dir).expect("читается");
        let frame = reader.read_frame(FrameIndex(1)).expect("кадр");
        assert_eq!(frame.region("full").expect("full").bytes, content, "{label}: весь кадр");
        assert_eq!(
            frame.region("center").expect("center").bytes,
            expected_crop(&content, stride),
            "{label}: вырезка"
        );
        let manifest = reader.manifest();
        assert_eq!(
            manifest.frame_record_bytes % BLOCK as u64,
            0,
            "{label}: шаг кратен блоку"
        );
        let raw = fs::read(series_dir.join("frames.bin")).expect("frames.bin");
        assert_eq!(raw.len() as u64, 2 * manifest.frame_record_bytes);
        let payload = manifest.frame_bytes as usize;
        assert!(
            raw[payload..manifest.frame_record_bytes as usize]
                .iter()
                .all(|byte| *byte == 0),
            "{label}: добивка"
        );
        assert!(verify(&series_dir).expect("проверка").is_usable(), "{label}");
    }
}

#[test]
fn frames_at_any_source_address_are_written_through_the_copy() {
    let dir = TestDir::new("aligned-copy");
    let contents: Vec<Vec<u8>> = (0..2).map(|frame| pattern(30_240, frame + 10)).collect();
    // Первый кадр выровнен, второй лежит по адресу «страница + 8»: оба идут через копию одинаково.
    let first = PlacedBytes::new(&contents[0], 0);
    let second = PlacedBytes::new(&contents[1], 8);
    let start = start_for(
        wide_camera_layout(),
        vec![RegionRequest::whole_buffer("full")],
        "aligned-copy",
    );

    let recorded = record_series(&dir.series_dir(), start, &[first.bytes(), second.bytes()]);

    assert_eq!(recorded.summary.frames_io.frames_written_directly, 0);
    assert_eq!(
        recorded.summary.frames_io.frames_written_via_copy, 2,
        "оба кадра, и выровненный, и нет, прошли через копию"
    );
    let manifest = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    assert_eq!(
        manifest.frames_io.frames_written_via_copy, 2,
        "факт сохранён в манифесте"
    );
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("читается");
    for (index, content) in contents.iter().enumerate() {
        let frame = reader.read_frame(FrameIndex(index as u64)).expect("кадр");
        assert_eq!(
            &frame.region("full").expect("full").bytes,
            content,
            "кадр {index} побайтно"
        );
    }
    assert!(verify(&dir.series_dir()).expect("проверка").is_usable());
}

#[test]
fn writer_never_hands_camera_memory_to_the_direct_sink() {
    // Приёмник отвечает EFAULT на любую запись из памяти источника (как ядро на dma-buf камеры):
    // серия пишется успешно только если писатель ВСЕГДА копирует кадр и не показывает память камеры.
    let dir = TestDir::new("aligned-no-camera-memory");
    let contents: Vec<Vec<u8>> = (0..4).map(|frame| pattern(40_960, frame + 20)).collect();
    let placed: Vec<PlacedBytes> = contents.iter().map(|content| PlacedBytes::new(content, 0)).collect();
    let sources: Vec<&[u8]> = placed.iter().map(PlacedBytes::bytes).collect();
    let start = start_for(
        main_camera_layout(),
        vec![RegionRequest::whole_buffer("full"), small_crop()],
        "aligned-no-camera-memory",
    );

    let recorded = record_series(&dir.series_dir(), start, &sources);

    let journal = recorded.journal.lock().unwrap();
    assert_eq!(journal.writes.len(), 4);
    for write in &journal.writes {
        let overlaps_source = sources.iter().any(|source| {
            let (from, len) = (source.as_ptr() as usize, source.len());
            write.address < from + len && from < write.address + write.len
        });
        assert!(!overlaps_source, "запись не должна читать память камеры");
    }
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("читается");
    for (index, content) in contents.iter().enumerate() {
        let frame = reader.read_frame(FrameIndex(index as u64)).expect("кадр, CRC верен");
        assert_eq!(&frame.region("full").expect("full").bytes, content);
    }
}

/// Серия из трёх кадров «ширика» на проверяющем приёмнике для тестов проверки файла.
fn write_wide_series(dir: &Path) {
    let contents: Vec<Vec<u8>> = (0..3).map(|frame| pattern(30_240, frame)).collect();
    let placed: Vec<PlacedBytes> = contents.iter().map(|content| PlacedBytes::new(content, 0)).collect();
    let sources: Vec<&[u8]> = placed.iter().map(PlacedBytes::bytes).collect();
    record_series(
        dir,
        start_for(
            wide_camera_layout(),
            vec![RegionRequest::whole_buffer("full")],
            "verify-padding",
        ),
        &sources,
    );
}

#[test]
fn verify_catches_truncated_padding_of_the_last_record() {
    let dir = TestDir::new("aligned-cut-padding");
    write_wide_series(&dir.series_dir());
    let frames_path = dir.series_dir().join("frames.bin");
    // Срезаем часть добивки последнего кадра: полезные байты целы, но шаг записи неполный.
    let file = fs::OpenOptions::new().write(true).open(&frames_path).expect("открыть");
    file.set_len(3 * 32_768 - 100).expect("обрезать");

    let report = verify(&dir.series_dir()).expect("проверка");
    assert!(!report.is_usable());
    assert!(
        report.problems.contains(&VerifyProblem::FramesFileShorterThanRecords {
            expected_bytes: 3 * 32_768,
            actual_bytes: 3 * 32_768 - 100,
        }),
        "проблемы: {:?}",
        report.problems
    );
    assert!(
        !report
            .problems
            .iter()
            .any(|problem| matches!(problem, VerifyProblem::CrcMismatch { .. })),
        "полезные байты не тронуты"
    );
}

#[test]
fn verify_catches_a_cut_into_payload_and_warns_about_trailing_bytes() {
    let dir = TestDir::new("aligned-cut-payload");
    write_wide_series(&dir.series_dir());
    let frames_path = dir.series_dir().join("frames.bin");
    let file = fs::OpenOptions::new().write(true).open(&frames_path).expect("открыть");
    file.set_len(2 * 32_768 + 10_000)
        .expect("обрезать в полезные байты третьего кадра");
    let report = verify(&dir.series_dir()).expect("проверка");
    assert!(
        report
            .problems
            .contains(&VerifyProblem::FrameTruncated { frame: FrameIndex(2) })
    );

    // Хвост после последней записи — предупреждение, серия при этом цела.
    let intact = TestDir::new("aligned-trailing");
    write_wide_series(&intact.series_dir());
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(intact.series_dir().join("frames.bin"))
        .expect("открыть");
    file.write_all(&[1, 2, 3]).expect("дописать хвост");
    let report = verify(&intact.series_dir()).expect("проверка");
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
    assert!(
        report
            .warnings
            .contains(&raw_series::VerifyWarning::TrailingBytesInFrames { bytes: 3 })
    );
}

#[test]
fn inconsistent_record_layout_in_the_manifest_is_a_typed_error() {
    let dir = TestDir::new("aligned-inconsistent");
    write_wide_series(&dir.series_dir());
    let manifest_path = dir.series_dir().join("series.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).expect("манифест")).expect("JSON");
    manifest["frame_record_bytes"] = serde_json::json!(30_240); // шаг не округлён до блока
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).expect("JSON")).expect("записать");

    let error = SeriesReader::open(&dir.series_dir()).expect_err("несогласованный шаг записи не читается");
    assert!(
        matches!(
            error,
            SeriesReadError::Manifest(ManifestReadError::InconsistentRecordLayout {
                frame_bytes: 30_240,
                record_alignment: 4096,
                frame_record_bytes: 30_240,
            })
        ),
        "{error}"
    );
}

#[test]
fn plain_file_sink_keeps_the_unaligned_layout_and_reports_buffered_mode() {
    let dir = TestDir::new("aligned-plain");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("plain")).expect("создать");
    writer.write_frame(header_for(0), &buffer_for(0)).expect("кадр");
    let summary = writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: CameraLostFrames::Counted(0),
        })
        .expect("закрыть");
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    let manifest = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    assert_eq!(
        (manifest.record_alignment, manifest.frame_record_bytes),
        (1, manifest.frame_bytes)
    );
    assert!(matches!(
        manifest.frames_io.write_mode,
        FramesWriteMode::Buffered { .. }
    ));
    assert_eq!(manifest.frames_io.frames_written_directly, 1);
    assert_eq!(
        fs::metadata(dir.series_dir().join("frames.bin")).expect("файл").len(),
        manifest.frame_bytes,
        "без выравнивания добивки нет"
    );
}
