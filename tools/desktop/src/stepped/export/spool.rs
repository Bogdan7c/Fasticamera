//! Приём картинок от рендера и их запись служебным потоком.
//!
//! Рендер зовёт приёмник на своём потоке внутри своего хода. Очередь ограничена: диск не успевает — рендер ждёт
//! (в пошаговом прогоне это законно: время сцены стоит, картинка от ожидания не меняется), память не растёт.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use render_loop::vulkan_backend::{
    FrameSumSink, ReadyPicture, ScreenFrameSum, SharedFrameSumSink, SumPixelFormat, VideoFrameSum,
};

use super::ExportError;
use super::request::ExportSelection;
use crate::stepped::config::FrameExportConfig;

/// Папка кандидатов внутри папки выгрузки; после сборки удаляется.
pub(super) const PENDING_DIR: &str = ".pending";
/// Значение счётчика «ни один кадр материала ещё не подавался».
const NOTHING_REACHED: u64 = u64::MAX;

/// Картинка, записанная на диск и ждущая своего номера.
#[derive(Debug)]
pub(super) struct SpooledPicture {
    pub path: PathBuf,
    pub seq: u64,
    pub pts_ns: i64,
    pub width: u32,
    pub height: u32,
    pub format: SumPixelFormat,
    pub crc32c: u32,
}

struct Job {
    meta: SpooledPicture,
    bytes: Vec<u8>,
}

struct Writer {
    jobs: SyncSender<Job>,
    thread: JoinHandle<Result<Vec<SpooledPicture>, String>>,
}

pub(super) struct PictureSpool {
    directory: PathBuf,
    selection: Arc<ExportSelection>,
    lag_frames: u64,
    reached: AtomicU64,
    recording: AtomicBool,
    accepted: AtomicU64,
    writer: Mutex<Option<Writer>>,
}

impl PictureSpool {
    pub(super) fn start(
        frames_dir: &Path,
        selection: Arc<ExportSelection>,
        config: FrameExportConfig,
    ) -> Result<Self, ExportError> {
        let directory = frames_dir.join(PENDING_DIR);
        let failed = |source| ExportError::File {
            path: directory.clone(),
            source,
        };
        std::fs::create_dir(&directory).map_err(failed)?;
        let (jobs, queue) = sync_channel(config.queue_pictures.get());
        let thread = std::thread::Builder::new()
            .name("frame-export".to_owned())
            .spawn(move || write_pictures(&queue))
            .map_err(failed)?;
        Ok(Self {
            directory,
            selection,
            lag_frames: u64::from(config.picture_lag_frames.get()),
            reached: AtomicU64::new(NOTHING_REACHED),
            recording: AtomicBool::new(false),
            accepted: AtomicU64::new(0),
            writer: Mutex::new(Some(Writer { jobs, thread })),
        })
    }

    pub(super) fn begin(&self) {
        self.recording.store(true, Ordering::SeqCst);
    }

    /// Подаётся кадр материала с этим номером.
    pub(super) fn reached(&self, index: u64) {
        self.reached.store(index, Ordering::SeqCst);
    }

    fn offer(&self, frame: &VideoFrameSum, picture: ReadyPicture) {
        // Кадр не из камеры (заполнитель перехода) номера материала не имеет.
        let (true, Some(seq)) = (self.recording.load(Ordering::SeqCst), frame.sequence) else {
            return;
        };
        let reached = self.reached.load(Ordering::SeqCst);
        if reached == NOTHING_REACHED
            || !self
                .selection
                .wants_any(reached.saturating_sub(self.lag_frames), reached)
        {
            return;
        }
        let number = self.accepted.fetch_add(1, Ordering::SeqCst);
        let job = Job {
            meta: SpooledPicture {
                path: self.directory.join(format!("{number}.raw")),
                seq,
                pts_ns: frame.pts_ns,
                width: picture.width,
                height: picture.height,
                format: picture.format,
                crc32c: frame.picture.crc32c,
            },
            bytes: picture.bytes,
        };
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(writer) = writer.as_ref()
            && writer.jobs.send(job).is_err()
        {
            // Поток записи умер: причину вернёт `finish`.
            tracing::error!(seq, "картинка кадра не передана на запись");
        }
    }

    /// Дожидается записи всех принятых картинок.
    pub(super) fn finish(&self) -> Result<Vec<SpooledPicture>, ExportError> {
        self.recording.store(false, Ordering::SeqCst);
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(Writer { jobs, thread }) = writer else {
            return Ok(Vec::new());
        };
        drop(jobs);
        thread
            .join()
            .map_err(|_| ExportError::Spool("поток записи упал".to_owned()))?
            .map_err(ExportError::Spool)
    }
}

/// Пишет картинки по одной. После первого сбоя очередь всё равно вычитывается, чтобы рендер не встал навсегда.
fn write_pictures(queue: &Receiver<Job>) -> Result<Vec<SpooledPicture>, String> {
    let mut written = Vec::new();
    let mut failure = None;
    for Job { meta, bytes } in queue {
        if failure.is_some() {
            continue;
        }
        match File::create_new(&meta.path).and_then(|mut file| file.write_all(&bytes)) {
            Ok(()) => written.push(meta),
            Err(error) => failure = Some(format!("{}: {error}", meta.path.display())),
        }
    }
    failure.map_or(Ok(written), Err)
}

/// Приёмник прогона с выгрузкой: суммы — прежнему приёмнику, картинка — в выгрузку.
pub(super) fn tee(sums: SharedFrameSumSink, spool: Arc<PictureSpool>) -> Arc<dyn FrameSumSink> {
    Arc::new(Tee { sums, spool })
}

struct Tee {
    sums: SharedFrameSumSink,
    spool: Arc<PictureSpool>,
}

impl FrameSumSink for Tee {
    fn video(&self, frame: &VideoFrameSum) {
        self.sums.video(frame);
    }

    fn video_picture(&self, frame: &VideoFrameSum, picture: ReadyPicture) {
        self.spool.offer(frame, picture);
    }

    fn screen(&self, frame: &ScreenFrameSum) {
        self.sums.screen(frame);
    }
}

impl std::fmt::Debug for Tee {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FrameExportTee").finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "spool_tests.rs"]
mod tests;
