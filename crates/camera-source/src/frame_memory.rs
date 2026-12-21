//! Память кадра: источник пишет в неё байты RAW, видеокарта читает их без второй копии (E71).
//!
//! Источник не знает, что это за память: в приложении её даёт видеокарта, в тестах — обычная куча. Связь «кадр
//! потока → буфер видеокарты» держится на адресе [`FrameBuffer::handle`]: источник отдаёт его кадром производителя,
//! импортёр настольной сборки находит по нему свой буфер.

use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

/// Раскладка кадра в памяти: столько же, сколько знал бы импортёр телефона про `AHardwareBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameMemoryLayout {
    /// Ширина кадра в пикселях.
    pub width: u32,
    /// Высота кадра в строках.
    pub height: u32,
    /// Шаг строки упакованного RAW10, байт.
    pub row_stride_bytes: u32,
    /// Размер кадра, байт.
    pub frame_bytes: usize,
}

/// Почему памяти под кадр нет.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameMemoryError {
    /// Видеокарта ещё не поднялась или не поднялась вовсе: кадру негде лежать.
    #[error("памяти под кадры нет: {reason}")]
    Unavailable {
        /// Причина словами.
        reason: String,
    },
    /// Выделение не удалось.
    #[error("память под кадр {bytes} байт не выделена: {reason}")]
    AllocationFailed {
        /// Сколько просили.
        bytes: usize,
        /// Причина словами.
        reason: String,
    },
}

/// Откуда источник берёт буферы кадров.
pub trait FrameMemory: Send + Sync {
    /// Выделяет один буфер под кадр. Зовётся при старте потока, а не на каждый кадр.
    fn allocate(&self, layout: FrameMemoryLayout) -> Result<Box<dyn FrameBuffer>, FrameMemoryError>;
}

/// Один буфер кадра.
///
/// Контракт владельца: писать можно, только когда буфер вернулся от всех потребителей И все их fence-ы
/// просигналили. Уничтожать — тогда же: видеокарта, читающая освобождённую память, зависает (`sim-02`).
pub trait FrameBuffer: Send {
    /// Постоянный адрес буфера: не меняется всю жизнь буфера и не совпадает с адресом другого живого буфера.
    fn handle(&self) -> BorrowedHardwareBuffer<'_>;

    /// Байты для записи, ровно `frame_bytes` раскладки.
    fn bytes_mut(&mut self) -> &mut [u8];

    /// Байты записаны: сделать их видимыми видеокарте. После вызова буфер можно отдавать потоку кадров.
    fn commit(&mut self) -> Result<(), FrameMemoryError>;
}
