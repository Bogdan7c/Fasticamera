//! Подставной приёмник байт кадров: как `O_DIRECT` (кратность блоку), с отказом на заданной записи и сбоем сброса.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs::File;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::Path;

use raw_series::{DurableWrite, FramesWriteMode, WriteAlignment};

/// Что приёмник делает не так, как обычный файл.
#[derive(Debug, Clone, Default)]
pub struct SinkPlan {
    /// Требует кратности адреса, длины и смещения этому блоку; `None` — как обычный файл.
    pub block_bytes: Option<usize>,
    /// С какой по счёту записи (с нуля, в пределах файла сегмента) приёмник отказывает.
    pub fail_on_write: Option<usize>,
    /// Код ошибки ОС при отказе: 28 — нет места, 5 — ошибка ввода-вывода.
    pub os_error: i32,
    /// Перед отказом успевает принять половину записи: в файле остаётся обрывок кадра.
    pub accept_half_before_failing: bool,
    pub fail_sync: bool,
}

impl SinkPlan {
    /// Приёмник «как `O_DIRECT`» с блоком `block_bytes`.
    pub fn block(block_bytes: usize) -> Self {
        Self {
            block_bytes: Some(block_bytes),
            ..Self::default()
        }
    }

    /// Приёмник отказывает на записи номер `write` (с нуля) ошибкой ОС `os_error`.
    pub fn failing(write: usize, os_error: i32) -> Self {
        Self {
            fail_on_write: Some(write),
            os_error,
            ..Self::default()
        }
    }

    /// Перед отказом приёмник успевает принять половину записи.
    pub fn torn(self) -> Self {
        Self {
            accept_half_before_failing: true,
            ..self
        }
    }

    /// Сброс на носитель не удаётся.
    pub fn failing_sync() -> Self {
        Self {
            fail_sync: true,
            ..Self::default()
        }
    }
}

pub const NO_SPACE_OS_ERROR: i32 = 28;
pub const IO_OS_ERROR: i32 = 5;

#[derive(Debug)]
pub struct TestSink {
    file: File,
    plan: SinkPlan,
    position: u64,
    writes_seen: usize,
    /// Смещения всех принятых записей и их длины: что приёмник реально получил.
    pub accepted: Vec<(u64, usize)>,
}

impl TestSink {
    pub fn open(path: &Path, plan: SinkPlan) -> io::Result<Self> {
        Ok(Self {
            file: File::create_new(path)?,
            plan,
            position: 0,
            writes_seen: 0,
            accepted: Vec::new(),
        })
    }
}

impl Write for TestSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let index = self.writes_seen;
        self.writes_seen += 1;
        if self.plan.fail_on_write == Some(index) {
            if self.plan.accept_half_before_failing {
                self.file.write_all(&bytes[..bytes.len() / 2])?;
            }
            return Err(io::Error::from_raw_os_error(self.plan.os_error));
        }
        if let Some(block) = self.plan.block_bytes {
            let is_aligned = (bytes.as_ptr() as usize).is_multiple_of(block)
                && bytes.len().is_multiple_of(block)
                && self.position.is_multiple_of(block as u64);
            if !is_aligned {
                // Так отвечает ядро на нарушение требований `O_DIRECT`.
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
        }
        self.file.write_all(bytes)?;
        self.accepted.push((self.position, bytes.len()));
        self.position += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl DurableWrite for TestSink {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        if self.plan.fail_sync {
            return Err(io::Error::other("подставной сбой sync"));
        }
        self.file.sync_all()
    }

    fn alignment(&self) -> WriteAlignment {
        match self.plan.block_bytes.and_then(NonZeroUsize::new) {
            Some(block) => WriteAlignment::Block(block),
            None => WriteAlignment::Unaligned,
        }
    }

    fn write_mode(&self) -> FramesWriteMode {
        if self.plan.block_bytes.is_some() {
            FramesWriteMode::Direct
        } else {
            FramesWriteMode::buffered("тестовый приёмник")
        }
    }
}
