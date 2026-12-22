//! Суммы кадров прогона в файлы папки прогона.
//!
//! Рендер зовёт приёмник на своём потоке и в своём ходу, поэтому строки ложатся в порядке кадров. Сбой записи не
//! роняет рендер: он запоминается и попадает в итог — прогон без сумм сравнивать нельзя.

use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use render_loop::vulkan_backend::{FrameSumSink, PictureSum, ScreenFrameSum, VideoFrameSum};
use serde::Serialize;

use crate::compare::{SCREEN_SUMS_FILE_NAME, ScreenSumLine, VIDEO_SUMS_FILE_NAME, VideoSumLine};

/// Сколько кадров каждого вида записано.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SumCounts {
    /// Кадров отдано кодеру видео.
    pub video: u64,
    /// Кадров нарисовано на экране.
    pub screen: u64,
}

/// Приёмник сумм над двумя файлами.
pub struct SumsFile {
    state: Mutex<State>,
}

struct State {
    video: BufWriter<File>,
    screen: BufWriter<File>,
    counts: SumCounts,
    /// Подготовка прогона не записывается: сравнивать надо то, что было с материалом.
    recording: bool,
    failure: Option<String>,
}

impl SumsFile {
    /// Создаёт оба файла в `run_dir`. До [`Self::begin`] суммы пропускаются.
    ///
    /// # Errors
    /// Файл не создан.
    pub fn create(run_dir: &Path) -> std::io::Result<Self> {
        let create = |name: &str| File::create_new(run_dir.join(name)).map(BufWriter::new);
        Ok(Self {
            state: Mutex::new(State {
                video: create(VIDEO_SUMS_FILE_NAME)?,
                screen: create(SCREEN_SUMS_FILE_NAME)?,
                counts: SumCounts::default(),
                recording: false,
                failure: None,
            }),
        })
    }

    /// С этого момента суммы пишутся.
    pub fn begin(&self) {
        self.lock().recording = true;
    }

    /// Дописывает файлы и отвечает, сколько кадров в них.
    ///
    /// # Errors
    /// Первый сбой записи за прогон.
    pub fn finish(&self) -> Result<SumCounts, String> {
        let mut state = self.lock();
        state.recording = false;
        let flushed = state.video.flush().and_then(|()| state.screen.flush());
        match (state.failure.take(), flushed) {
            (Some(failure), _) => Err(failure),
            (None, Err(error)) => Err(error.to_string()),
            (None, Ok(())) => Ok(state.counts),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn note(&mut self, written: std::io::Result<()>) {
        if let Err(error) = written {
            self.failure.get_or_insert_with(|| error.to_string());
        }
    }
}

fn write_line(file: &mut BufWriter<File>, line: &impl Serialize) -> std::io::Result<()> {
    serde_json::to_writer(&mut *file, line)?;
    file.write_all(b"\n")
}

/// Сумма картинки вместе с её размером и форматом: одинаковые байты другого размера — другая картинка.
fn format_name(picture: &PictureSum) -> String {
    format!("{:?}", picture.format)
}

impl FrameSumSink for SumsFile {
    fn video(&self, frame: &VideoFrameSum) {
        let mut state = self.lock();
        if !state.recording {
            return;
        }
        let line = VideoSumLine {
            seq: frame.sequence,
            pts_ns: frame.pts_ns,
            sum: frame.picture.crc32c.into(),
            width: frame.picture.width,
            height: frame.picture.height,
            format: format_name(&frame.picture),
        };
        let written = write_line(&mut state.video, &line);
        state.note(written);
        state.counts.video += 1;
    }

    fn screen(&self, frame: &ScreenFrameSum) {
        let mut state = self.lock();
        if !state.recording {
            return;
        }
        let line = ScreenSumLine {
            tick: frame.tick,
            shown_seq: frame.shown_sequence,
            sum: frame.picture.crc32c.into(),
            width: frame.picture.width,
            height: frame.picture.height,
            format: format_name(&frame.picture),
        };
        let written = write_line(&mut state.screen, &line);
        state.note(written);
        state.counts.screen += 1;
    }
}

impl fmt::Debug for SumsFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SumsFile")
            .field("counts", &self.lock().counts)
            .finish_non_exhaustive()
    }
}
