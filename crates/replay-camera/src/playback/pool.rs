//! Пул буферов одного потока: память выделяется при старте потока и живёт, пока не вернулись все кадры.
//!
//! Буфер либо свободен (лежит в пуле), либо у одного владельца ([`PooledBuffer`]): читателя, потока подачи, кадра у
//! приложения или жнеца. Сброс владельца возвращает буфер в пул. Писать в буфер можно только его владельцу, а
//! владельцем он снова становится лишь после возврата всеми и всех fence-ов — это и держит инвариант памяти кадра.

use std::sync::{Arc, Mutex, PoisonError};

use camera_source::{FrameBuffer, FrameMemory, FrameMemoryError, FrameMemoryLayout};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

struct PoolShared {
    layout: FrameMemoryLayout,
    free: Mutex<Vec<Box<dyn FrameBuffer>>>,
}

/// Пул буферов одной раскладки.
#[derive(Clone)]
pub struct FramePool {
    shared: Arc<PoolShared>,
    size: usize,
}

impl FramePool {
    /// Выделяет `size` буферов. Отказ любого — отказ всего пула: неполный пул голодал бы посреди сцены.
    pub fn allocate(
        memory: &dyn FrameMemory,
        layout: FrameMemoryLayout,
        size: usize,
    ) -> Result<Self, FrameMemoryError> {
        let mut free = Vec::with_capacity(size);
        for _ in 0..size {
            free.push(memory.allocate(layout)?);
        }
        Ok(Self {
            shared: Arc::new(PoolShared {
                layout,
                free: Mutex::new(free),
            }),
            size,
        })
    }

    pub fn layout(&self) -> FrameMemoryLayout {
        self.shared.layout
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Свободный буфер, если он есть.
    pub fn try_acquire(&self) -> Option<PooledBuffer> {
        let buffer = self.lock().pop()?;
        Some(PooledBuffer {
            buffer: Some(buffer),
            pool: Arc::clone(&self.shared),
        })
    }

    pub fn free_count(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Box<dyn FrameBuffer>>> {
        // Список буферов целостен после любой операции: чужая паника ему не вредит.
        self.shared.free.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Буфер на руках. Сброс возвращает его в пул.
pub struct PooledBuffer {
    buffer: Option<Box<dyn FrameBuffer>>,
    pool: Arc<PoolShared>,
}

impl PooledBuffer {
    pub fn handle(&self) -> BorrowedHardwareBuffer<'_> {
        self.boxed().handle()
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        match self.buffer.as_mut() {
            Some(buffer) => buffer.bytes_mut(),
            // Пусто только после `quarantine`, а он забирает буфер вместе с `self`.
            None => &mut [],
        }
    }

    /// Байты записаны: сделать их видимыми видеокарте.
    pub fn commit(&mut self) -> Result<(), FrameMemoryError> {
        match self.buffer.as_mut() {
            Some(buffer) => buffer.commit(),
            None => Err(FrameMemoryError::Unavailable {
                reason: "буфера нет".to_owned(),
            }),
        }
    }

    /// Буфер, чей fence не дождались: видеокарта, возможно, ещё читает его. Память не освобождается и не
    /// переиспользуется никогда.
    pub fn quarantine(mut self) {
        if let Some(buffer) = self.buffer.take() {
            std::mem::forget(buffer);
        }
    }

    fn boxed(&self) -> &dyn FrameBuffer {
        match self.buffer.as_deref() {
            Some(buffer) => buffer,
            // Недостижимо: `quarantine` забирает `self`, других путей убрать буфер нет.
            None => unreachable!("буфер есть, пока жив владелец"),
        }
    }
}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            self.pool
                .free
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(buffer);
        }
    }
}
