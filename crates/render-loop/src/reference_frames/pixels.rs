//! Пиксели снятого эталона: приёмный буфер видеокарты, занятый, пока значение живо.

use std::sync::Arc;

use gpu_vulkan::error::GpuError;
use gpu_vulkan::host_buffer::HostBuffer;

/// Копия не прочиталась из буфера.
#[derive(Debug, thiserror::Error)]
#[error("пиксели эталона не прочитаны: {0}")]
pub struct ReferencePixelsUnreadable(#[from] GpuError);

/// Пиксели эталона. Ссылка на буфер пула: буфер свободен для следующей копии, когда это значение уничтожено.
pub struct ReferencePixels {
    buffer: Arc<HostBuffer>,
}

impl ReferencePixels {
    pub(crate) fn new(buffer: Arc<HostBuffer>) -> Self {
        Self { buffer }
    }

    /// Длина копии, байт (буфер выделен ровно по размеру картинки).
    pub fn byte_length(&self) -> usize {
        // Буфер такого размера отображён в адресное пространство, значит длина в `usize` помещается.
        usize::try_from(self.buffer.size_bytes()).unwrap_or(usize::MAX)
    }

    /// Копирует пиксели из памяти видеокарты (мегабайты: не на потоке рендера).
    pub fn read(&self) -> Result<Vec<u8>, ReferencePixelsUnreadable> {
        Ok(self.buffer.read_bytes(0, self.byte_length())?)
    }
}

impl std::fmt::Debug for ReferencePixels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "ReferencePixels({} байт)", self.byte_length())
    }
}
