//! Конвейерная запись: кадр готовится в ячейку (`FrameStager`) отдельно от записи ячейки
//! (`SeriesWriter::write_staged_frame`). Проверяем результат на диске, а не вызовы: байты файла, CRC,
//! журнал и чтение серии читателем.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::Path;

use common::*;
use raw_series::{
    CameraLostFrames, ClosingFacts, DurableWrite, FrameIndex, FramesWriteMode, RegionRequest, SeriesOutcome,
    SeriesReader, SeriesTermination, SeriesWriteError, SeriesWriter, VerifyProblem, WriteAlignment, verify,
};

const BLOCK: usize = 4096;

/// Приёмник «как O_DIRECT»: отвергает запись с адресом, длиной или смещением, не кратными блоку,
/// и может «кончить место» с заданной записи.
struct BlockSink {
    file: fs::File,
    position: u64,
    full_from_write: Option<usize>,
    writes_seen: usize,
}

impl BlockSink {
    fn open(path: &Path, full_from_write: Option<usize>) -> io::Result<Self> {
        Ok(Self {
            file: fs::File::create_new(path)?,
            position: 0,
            full_from_write,
            writes_seen: 0,
        })
    }
}

impl Write for BlockSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.full_from_write.is_some_and(|from| self.writes_seen >= from) {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        self.writes_seen += 1;
        let aligned = (bytes.as_ptr() as usize).is_multiple_of(BLOCK)
            && bytes.len().is_multiple_of(BLOCK)
            && self.position.is_multiple_of(BLOCK as u64);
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

impl DurableWrite for BlockSink {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn alignment(&self) -> WriteAlignment {
        WriteAlignment::Block(NonZeroUsize::new(BLOCK).expect("блок"))
    }

    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::Direct
    }
}

fn closing() -> ClosingFacts {
    ClosingFacts {
        termination: SeriesTermination::ReachedRequestedLength,
        end_facts: facts(),
        reader_pool_exhaustions: 0,
        camera_lost_frames: CameraLostFrames::Counted(0),
    }
}

fn block_writer(dir: &Path, id: &str, full_from_write: Option<usize>) -> SeriesWriter<BlockSink> {
    SeriesWriter::create_with_frames_sink(dir, default_start(id), |path| BlockSink::open(path, full_from_write))
        .expect("создать серию")
}

fn journal_lines(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("frames.jsonl"))
        .expect("журнал")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn staged_series_reads_back_the_same_regions_and_bytes_as_the_cell_took() {
    let dir = TestDir::new("staged-roundtrip");
    let series_dir = dir.series_dir();
    let mut writer = block_writer(&series_dir, "staged-roundtrip", None);
    let stager = writer.frame_stager();
    let mut cell = stager.new_cell();
    for sequence in 0..3u64 {
        let buffer = buffer_for(sequence);
        let facts = stager.stage_frame(&buffer, &mut cell).expect("подготовка");
        assert_eq!(facts.useful_bytes, writer.manifest().frame_bytes);
        // Одна и та же ячейка переиспользуется на каждом кадре.
        let index = writer.write_staged_frame(header_for(sequence), &cell).expect("запись");
        assert_eq!(index, FrameIndex(sequence));
    }
    let summary = writer.finish(closing()).expect("закрыть");
    assert_eq!(summary.counters.written, 3);
    assert_eq!(summary.frames_io.frames_written_via_copy, 3);

    let mut reader = SeriesReader::open(&series_dir).expect("читается");
    for sequence in 0..3u64 {
        let buffer = buffer_for(sequence);
        let frame = reader.read_frame(FrameIndex(sequence)).expect("кадр с проверкой CRC");
        assert_eq!(frame.region("full").expect("full").bytes, buffer);
        assert_eq!(
            frame.region("center").expect("center").bytes,
            expected_crop_bytes(&buffer)
        );
    }
    let raw = fs::read(series_dir.join("frames.bin")).expect("frames.bin");
    let record = reader.manifest().frame_record_bytes as usize;
    assert_eq!(raw.len(), 3 * record, "по шагу записи на кадр");
    let useful = reader.manifest().frame_bytes as usize;
    assert!(
        raw[useful..record].iter().all(|byte| *byte == 0),
        "добивка нулями, без чужих байт прошлого кадра"
    );
    assert!(verify(&series_dir).expect("проверка").is_usable());
}

#[test]
fn staged_write_gives_the_same_files_as_the_plain_write_frame() {
    let plain_dir = TestDir::new("staged-vs-plain-a");
    let staged_dir = TestDir::new("staged-vs-plain-b");
    let mut plain = block_writer(&plain_dir.series_dir(), "same", None);
    let mut staged = block_writer(&staged_dir.series_dir(), "same", None);
    let stager = staged.frame_stager();
    let mut cell = stager.new_cell();
    for sequence in 0..2u64 {
        let buffer = buffer_for(sequence);
        plain
            .write_frame(header_for(sequence), &buffer)
            .expect("обычная запись");
        stager.stage_frame(&buffer, &mut cell).expect("подготовка");
        staged
            .write_staged_frame(header_for(sequence), &cell)
            .expect("запись ячейки");
    }
    plain.finish(closing()).expect("закрыть");
    staged.finish(closing()).expect("закрыть");
    for file in ["frames.bin", "frames.jsonl"] {
        assert_eq!(
            fs::read(plain_dir.series_dir().join(file)).expect("файл"),
            fs::read(staged_dir.series_dir().join(file)).expect("файл"),
            "{file}: конвейерная запись обязана давать те же байты и тот же журнал (CRC, смещения)"
        );
    }
}

#[test]
fn unprepared_cell_is_rejected_without_poisoning_or_touching_the_journal() {
    let dir = TestDir::new("staged-unprepared");
    let mut writer = block_writer(&dir.series_dir(), "unprepared", None);
    let stager = writer.frame_stager();
    let empty_cell = stager.new_cell();
    let error = writer
        .write_staged_frame(header_for(0), &empty_cell)
        .expect_err("пустая ячейка");
    assert!(matches!(error, SeriesWriteError::StagedFrameRejected { .. }), "{error}");
    assert_eq!(writer.frames_written(), 0);
    assert!(journal_lines(&dir.series_dir()).is_empty(), "журнал не тронут");
    // Писатель не отравлен: следующий нормальный кадр принимается.
    writer
        .write_frame(header_for(0), &buffer_for(0))
        .expect("писатель здоров");
}

#[test]
fn cell_made_for_weaker_alignment_is_rejected() {
    let aligned_dir = TestDir::new("staged-weak-a");
    let plain_dir = TestDir::new("staged-weak-b");
    let mut block_series = block_writer(&aligned_dir.series_dir(), "weak", None);
    // Обычный файл: выравнивание не требуется, ячейка — с блоком 1.
    let plain_series = SeriesWriter::create(&plain_dir.series_dir(), default_start("weak-plain")).expect("серия");
    let weak_stager = plain_series.frame_stager();
    let mut weak_cell = weak_stager.new_cell();
    weak_stager
        .stage_frame(&buffer_for(0), &mut weak_cell)
        .expect("подготовка");

    let error = block_series
        .write_staged_frame(header_for(0), &weak_cell)
        .expect_err("ячейка не подходит приёмнику с блоком 4096");
    assert!(matches!(error, SeriesWriteError::StagedFrameRejected { .. }), "{error}");
    assert_eq!(block_series.frames_written(), 0);
    assert!(journal_lines(&aligned_dir.series_dir()).is_empty());
}

/// Ячейка другой раскладки после `adopt_cell` — полноценная ячейка новой: писатель её принимает, байты верные.
#[test]
fn an_adopted_cell_writes_frames_of_the_new_layout_and_forgets_the_old_frame() {
    let small_dir = TestDir::new("staged-adopt-small");
    let large_dir = TestDir::new("staged-adopt-large");
    // Без выравнивания шаг записи равен размеру кадра, и две раскладки (буфер и буфер с вырезкой) честно разные.
    let whole_only = start_with(
        stream_passport(not_calibrated()),
        vec![RegionRequest::whole_buffer("full")],
        "adopt-small",
    );
    let small = SeriesWriter::create(&small_dir.series_dir(), whole_only).expect("серия");
    let mut large = SeriesWriter::create(&large_dir.series_dir(), default_start("adopt-large")).expect("серия");
    let (small_stager, large_stager) = (small.frame_stager(), large.frame_stager());
    let growth = large_stager.record_bytes() - small_stager.record_bytes();
    assert!(growth > 0, "раскладки теста обязаны отличаться шагом");

    let mut cell = small_stager.new_cell_with_headroom(growth as usize);
    small_stager
        .stage_frame(&buffer_for(9), &mut cell)
        .expect("прежний кадр");
    let mut cell = large_stager.adopt_cell(cell).expect("помещается в запас");
    assert!(cell.facts().is_none(), "кадр прежней раскладки не «готов» для новой");
    large_stager
        .stage_frame(&buffer_for(0), &mut cell)
        .expect("кадр новой раскладки");
    large.write_staged_frame(header_for(0), &cell).expect("писатель принял");
    large.finish(closing()).expect("закрыть");
    let mut reader = SeriesReader::open(&large_dir.series_dir()).expect("читается");
    let frame = reader.read_frame(FrameIndex(0)).expect("кадр с проверкой CRC");
    assert_eq!(frame.region("full").expect("full").bytes, buffer_for(0));
    assert_eq!(
        frame.region("center").expect("center").bytes,
        expected_crop_bytes(&buffer_for(0))
    );

    // Без запаса ячейка не подходит и возвращается целой.
    let mut tight = small_stager.new_cell();
    small_stager.stage_frame(&buffer_for(1), &mut tight).expect("кадр");
    let facts = tight.facts().expect("кадр готов");
    let returned = large_stager.adopt_cell(tight).expect_err("шаг больше памяти");
    assert_eq!(returned.facts(), Some(facts), "ячейка возвращена нетронутой");
}

#[test]
fn failed_staging_leaves_the_cell_unprepared() {
    let dir = TestDir::new("staged-bad-buffer");
    let writer = block_writer(&dir.series_dir(), "bad-buffer", None);
    let stager = writer.frame_stager();
    let mut cell = stager.new_cell();
    stager.stage_frame(&buffer_for(0), &mut cell).expect("хороший кадр");
    assert!(cell.facts().is_some());
    let short = &buffer_for(1)[..10];
    let error = stager.stage_frame(short, &mut cell).expect_err("короткий буфер");
    assert!(
        matches!(error, SeriesWriteError::BufferLengthMismatch { .. }),
        "{error}"
    );
    assert!(
        cell.facts().is_none(),
        "прошлый кадр не должен остаться «готовым» после неудачи"
    );
}

#[test]
fn storage_full_on_a_staged_write_is_out_of_space_and_leaves_no_written_line() {
    let dir = TestDir::new("staged-full");
    let series_dir = dir.series_dir();
    // Первая запись проходит, вторая — «нет места».
    let mut writer = block_writer(&series_dir, "full", Some(1));
    let stager = writer.frame_stager();
    let mut cell = stager.new_cell();
    stager.stage_frame(&buffer_for(0), &mut cell).expect("подготовка");
    writer.write_staged_frame(header_for(0), &cell).expect("первый кадр");
    stager.stage_frame(&buffer_for(1), &mut cell).expect("подготовка");
    let error = writer.write_staged_frame(header_for(1), &cell).expect_err("нет места");
    assert!(error.is_out_of_space(), "{error}");
    assert_eq!(journal_lines(&series_dir).len(), 1, "в журнале только записанный кадр");
    let after = writer.write_staged_frame(header_for(2), &cell).expect_err("отравлен");
    assert!(matches!(after, SeriesWriteError::Poisoned), "{after}");
    let summary = writer
        .finish(ClosingFacts {
            termination: SeriesTermination::OutOfSpace,
            ..closing()
        })
        .expect("закрыть");
    assert_eq!(summary.counters.written, 1);
    let report = verify(&series_dir).expect("проверка");
    // Единственная «проблема» — честно названный исход; потерянных кадров без названия нет.
    assert!(
        matches!(
            report.problems.as_slice(),
            [VerifyProblem::OutcomeNotSuccessful {
                outcome: SeriesOutcome::OutOfSpace
            }]
        ),
        "{:?}",
        report.problems
    );
    let mut reader = SeriesReader::open(&series_dir).expect("читается");
    let frame = reader
        .read_frame(FrameIndex(0))
        .expect("записанный кадр читается с проверкой CRC");
    assert_eq!(frame.region("full").expect("full").bytes, buffer_for(0));
}
