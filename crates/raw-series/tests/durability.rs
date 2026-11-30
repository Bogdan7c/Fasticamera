//! Долговечность закрытия серии: данные сбрасываются на носитель ДО итога в манифесте,
//! а сбой сброса не даёт серии стать «завершённой».

// В тестах падение (`expect`) и есть способ сообщить о провале.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::*;
use raw_series::{
    CameraLostFrames, ClosingFacts, DurableWrite, SeriesManifest, SeriesOutcome, SeriesTermination, SeriesWriteError,
    SeriesWriter,
};

/// Подставной приёмник кадров: пишет в файл, а при сбросе подглядывает, какой итог уже лежит в манифесте.
struct SpySink {
    file: fs::File,
    series_dir: PathBuf,
    /// Итог в манифесте в момент вызова `sync_to_storage` (None — сброса не было).
    outcome_seen_at_sync: Arc<Mutex<Option<SeriesOutcome>>>,
    fail_flush: bool,
    fail_sync: bool,
}

impl Write for SpySink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.fail_flush {
            return Err(io::Error::other("подставной сбой flush"));
        }
        self.file.flush()
    }
}

impl DurableWrite for SpySink {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        let manifest = SeriesManifest::read_from(&self.series_dir).expect("манифест уже есть");
        *self.outcome_seen_at_sync.lock().unwrap() = Some(manifest.outcome);
        if self.fail_sync {
            return Err(io::Error::other("подставной сбой sync"));
        }
        self.file.sync_all()
    }
}

struct Failures {
    flush: bool,
    sync: bool,
}

/// Серия из двух кадров на подставном приёмнике; возвращает писатель и то, что приёмник увидит при сбросе.
fn writer_with_spy(dir: &Path, failures: Failures) -> (SeriesWriter<SpySink>, Arc<Mutex<Option<SeriesOutcome>>>) {
    let seen = Arc::new(Mutex::new(None));
    let seen_for_sink = Arc::clone(&seen);
    let series_dir = dir.to_owned();
    let mut writer = SeriesWriter::create_with_frames_sink(dir, default_start("durable"), move |path| {
        Ok(SpySink {
            file: fs::File::create_new(path)?,
            series_dir,
            outcome_seen_at_sync: seen_for_sink,
            fail_flush: failures.flush,
            fail_sync: failures.sync,
        })
    })
    .expect("создать");
    for sequence in 0..2u64 {
        writer
            .write_frame(header_for(sequence), &buffer_for(sequence))
            .expect("кадр");
    }
    (writer, seen)
}

fn closing(termination: SeriesTermination) -> ClosingFacts {
    ClosingFacts {
        termination,
        end_facts: facts(),
        reader_pool_exhaustions: 0,
        camera_lost_frames: CameraLostFrames::Counted(0),
    }
}

#[test]
fn frames_are_synced_to_storage_before_the_outcome_replaces_in_progress() {
    let dir = TestDir::new("durable-order");
    let (writer, seen) = writer_with_spy(
        &dir.series_dir(),
        Failures {
            flush: false,
            sync: false,
        },
    );
    let summary = writer
        .finish(closing(SeriesTermination::ReachedRequestedLength))
        .expect("закрыть");
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    assert_eq!(
        *seen.lock().unwrap(),
        Some(SeriesOutcome::InProgress),
        "в момент сброса данных итог ещё не записан"
    );
    let on_disk = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    assert_eq!(on_disk.outcome, SeriesOutcome::Completed);
}

#[test]
fn failed_sync_makes_the_series_write_failed_and_returns_the_error() {
    let dir = TestDir::new("durable-sync-fails");
    let (writer, _) = writer_with_spy(
        &dir.series_dir(),
        Failures {
            flush: false,
            sync: true,
        },
    );
    let error = writer
        .finish(closing(SeriesTermination::ReachedRequestedLength))
        .expect_err("сброс не удался — серия не завершена");
    assert!(matches!(error, SeriesWriteError::Io { .. }), "получено {error:?}");
    let on_disk = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    match on_disk.outcome {
        SeriesOutcome::WriteFailed { message } => assert!(message.contains("sync"), "сообщение: {message}"),
        other => panic!("ждали WriteFailed, на диске {other:?}"),
    }
}

#[test]
fn failed_flush_makes_the_series_write_failed_and_returns_the_error() {
    let dir = TestDir::new("durable-flush-fails");
    let (writer, _) = writer_with_spy(
        &dir.series_dir(),
        Failures {
            flush: true,
            sync: false,
        },
    );
    writer
        .finish(closing(SeriesTermination::ReachedRequestedLength))
        .expect_err("flush не удался — серия не завершена");
    let on_disk = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    assert!(
        matches!(on_disk.outcome, SeriesOutcome::WriteFailed { .. }),
        "{:?}",
        on_disk.outcome
    );
}

#[test]
fn out_of_space_outcome_is_not_overwritten_by_a_later_sync_failure() {
    let dir = TestDir::new("durable-keeps-enospc");
    let (writer, _) = writer_with_spy(
        &dir.series_dir(),
        Failures {
            flush: false,
            sync: true,
        },
    );
    writer
        .finish(closing(SeriesTermination::OutOfSpace))
        .expect_err("сброс не удался");
    let on_disk = SeriesManifest::read_from(&dir.series_dir()).expect("манифест");
    assert_eq!(on_disk.outcome, SeriesOutcome::OutOfSpace);
}
