//! Память кадра в куче вместо видеокарты. Подключается и внутренним тестом подачи, поэтому зависит только от
//! контрактов.

#![allow(clippy::expect_used, dead_code, reason = "общий для нескольких наборов тестов")]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use camera_source::{FrameBuffer, FrameMemory, FrameMemoryError, FrameMemoryLayout};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

/// Память кадра в куче. Считает выделенные и живые буферы.
#[derive(Default)]
pub struct HeapMemory {
    pub alive: Arc<AtomicUsize>,
    /// Сколько ближайших выделений отклонить: «видеокарте нечего дать».
    pub refusals_left: Arc<AtomicUsize>,
    /// Сколько выделений отклонено.
    pub refused: Arc<AtomicUsize>,
    pub disk: SlowDisk,
}

/// Подставной медленный диск: `commit` зовётся на потоке чтения сразу после байтов кадра, задержка в нём — это
/// задержка чтения.
#[derive(Default, Clone)]
pub struct SlowDisk {
    pub delay_ms: Arc<AtomicU64>,
    reading: Arc<AtomicUsize>,
    /// Наибольшее число чтений, шедших одновременно.
    pub most_at_once: Arc<AtomicUsize>,
}

struct HeapBuffer {
    bytes: Vec<u8>,
    alive: Arc<AtomicUsize>,
    disk: SlowDisk,
}

impl Drop for HeapBuffer {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FrameBuffer for HeapBuffer {
    fn handle(&self) -> BorrowedHardwareBuffer<'_> {
        let pointer = NonNull::new(self.bytes.as_ptr().cast_mut().cast::<c_void>()).expect("непустой буфер");
        // SAFETY: «буфер» теста — сами байты; они живут и не переезжают, пока жив `HeapBuffer`.
        unsafe { BorrowedHardwareBuffer::from_raw(pointer) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    fn commit(&mut self) -> Result<(), FrameMemoryError> {
        let delay = self.disk.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            let at_once = self.disk.reading.fetch_add(1, Ordering::SeqCst) + 1;
            self.disk.most_at_once.fetch_max(at_once, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(delay));
            self.disk.reading.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

impl FrameMemory for HeapMemory {
    fn allocate(&self, layout: FrameMemoryLayout) -> Result<Box<dyn FrameBuffer>, FrameMemoryError> {
        let refuse = self
            .refusals_left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
            .is_ok();
        if refuse {
            self.refused.fetch_add(1, Ordering::SeqCst);
            return Err(FrameMemoryError::Unavailable {
                reason: "видеокарты нет".to_owned(),
            });
        }
        self.alive.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(HeapBuffer {
            bytes: vec![0; layout.frame_bytes],
            alive: Arc::clone(&self.alive),
            disk: self.disk.clone(),
        }))
    }
}
