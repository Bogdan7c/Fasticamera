//! Раскладка буфера кадра RAW для чтения процессором: из описания буфера (`AHardwareBuffer_describe`)
//! в шаг строки в байтах и длину области памяти, а также смысловые ошибки такого чтения.
//!
//! Зачем отдельно от вызовов NDK: размер области, которую мы показываем как `&[u8]`, определяется
//! арифметикой над описанием, и ошибка в ней — выход за границу буфера. Поэтому арифметика живёт здесь,
//! проверяется тестами на ПК и не знает про NDK.
//!
//! Единицы шага (факт 00 C4): у RAW10 `stride` описания — в **байтах**, у RAW16 — в **пикселях** по 2 байта.
//! Длина буфера всегда `шаг в байтах × высота` (RAW10 4096×3072: 5120 × 3072 = 15 728 640 байт).

use camera_contract::raw_format::RawFormat;

use crate::tags;

/// Что `AHardwareBuffer_describe` сообщил о буфере (только нужные чтению поля).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferDescription {
    /// Код формата буфера (`AHARDWAREBUFFER_FORMAT_*`; у RAW10 и RAW16 совпадает с кодом формата образа).
    pub format_code: u32,
    /// Ширина в пикселях.
    pub width: u32,
    /// Высота в строках.
    pub height: u32,
    /// Шаг строки в единицах формата (см. модуль): байты у RAW10, пиксели у RAW16.
    pub stride: u32,
    /// Usage-флаги, с которыми буфер создан.
    pub usage: u64,
}

/// Как лежат байты кадра в заблокированном буфере.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuFrameLayout {
    format: RawFormat,
    width: u32,
    height: u32,
    row_stride_bytes: usize,
    byte_len: usize,
}

/// Почему буфер нельзя прочитать процессором.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CpuFrameReadError {
    /// Формат буфера — не RAW10 и не RAW16: раскладку мы не знаем.
    #[error("формат буфера 0x{format_code:x} не RAW10 и не RAW16: раскладка неизвестна")]
    UnsupportedFormat { format_code: u32 },
    /// Ширина или высота нулевая: описание не похоже на кадр.
    #[error("нулевой размер буфера {width}×{height}")]
    EmptyFrame { width: u32, height: u32 },
    /// Шаг строки меньше самой строки: так буфер описать нельзя.
    #[error("шаг строки {row_stride_bytes} байт меньше строки кадра ({min_row_bytes} байт)")]
    StrideTooSmall { row_stride_bytes: u64, min_row_bytes: u64 },
    /// Размеры не помещаются в адресное пространство.
    #[error("размер кадра {width}×{height} при шаге {row_stride_bytes} байт переполняет usize")]
    SizeOverflow {
        width: u32,
        height: u32,
        row_stride_bytes: u64,
    },
    /// Буфер создан без CPU-usage: читать его процессором нельзя (поток кадров не решил читать процессором при создании reader-а).
    #[error(
        "буфер создан без CPU_READ (usage 0x{buffer_usage:x}): поток кадров должен быть пересобран с чтением процессором (тумблер «RAW Scene»)"
    )]
    NoCpuReadUsage { buffer_usage: u64 },
    /// `AHardwareBuffer_lock` вернул `-EINVAL`: usage несовместим с буфером или у буфера несколько слоёв.
    #[error("AHardwareBuffer_lock отказал с EINVAL: usage блокировки несовместим с буфером")]
    LockRejected,
    /// `AHardwareBuffer_lock` вернул другой код ошибки.
    #[error("AHardwareBuffer_lock вернул код {status}")]
    LockFailed { status: i32 },
    /// `lock` отчитался успехом, но адрес памяти пустой.
    #[error("AHardwareBuffer_lock вернул успех без адреса памяти")]
    NullAddress,
    /// Fence кадра не сигналит дольше отведённого времени.
    #[error("acquire-fence кадра не сигнален за {timeout_ms} мс")]
    FenceTimeout { timeout_ms: u64 },
    /// Сам `poll` по fence вернул ошибку ОС (`errno`).
    #[error("ожидание acquire-fence не удалось: poll вернул errno {errno}")]
    FenceWaitFailed { errno: i32 },
    /// Fence в состоянии ошибки (или дескриптор негоден): `poll` отдал маску `revents` с `POLLERR`/`POLLNVAL`/
    /// `POLLHUP`. Буфер читать нельзя: целостность кадра не гарантирована.
    #[error("acquire-fence в состоянии ошибки (poll revents 0x{revents:x})")]
    FenceInErrorState { revents: i16 },
}

impl CpuFrameLayout {
    /// Строит раскладку по описанию буфера или называет, чем оно плохо.
    pub fn from_description(description: &BufferDescription) -> Result<Self, CpuFrameReadError> {
        let format = format_from_code(description.format_code)?;
        if description.usage & tags::USAGE_CPU_READ_RARELY == 0 {
            return Err(CpuFrameReadError::NoCpuReadUsage {
                buffer_usage: description.usage,
            });
        }
        if description.width == 0 || description.height == 0 {
            return Err(CpuFrameReadError::EmptyFrame {
                width: description.width,
                height: description.height,
            });
        }
        let row_stride_bytes = u64::from(description.stride) * u64::from(bytes_per_stride_unit(format));
        let min_row_bytes = min_row_bytes(format, description.width);
        if row_stride_bytes < min_row_bytes {
            return Err(CpuFrameReadError::StrideTooSmall {
                row_stride_bytes,
                min_row_bytes,
            });
        }
        let overflow = || CpuFrameReadError::SizeOverflow {
            width: description.width,
            height: description.height,
            row_stride_bytes,
        };
        let row_stride_usize = usize::try_from(row_stride_bytes).map_err(|_| overflow())?;
        let height_usize = usize::try_from(description.height).map_err(|_| overflow())?;
        let byte_len = row_stride_usize.checked_mul(height_usize).ok_or_else(overflow)?;
        Ok(Self {
            format,
            width: description.width,
            height: description.height,
            row_stride_bytes: row_stride_usize,
            byte_len,
        })
    }

    pub fn format(&self) -> RawFormat {
        self.format
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Шаг между началами строк в байтах.
    pub fn row_stride_bytes(&self) -> usize {
        self.row_stride_bytes
    }

    /// Сколько байт занимает весь кадр (`шаг × высота`).
    pub fn byte_len(&self) -> usize {
        self.byte_len
    }
}

/// Переводит код `AHARDWAREBUFFER_FORMAT_*` в формат RAW.
fn format_from_code(format_code: u32) -> Result<RawFormat, CpuFrameReadError> {
    if i32::try_from(format_code) == Ok(tags::IMAGE_FORMAT_RAW10) {
        Ok(RawFormat::Raw10)
    } else if i32::try_from(format_code) == Ok(tags::IMAGE_FORMAT_RAW16) {
        Ok(RawFormat::Raw16)
    } else {
        Err(CpuFrameReadError::UnsupportedFormat { format_code })
    }
}

/// Сколько байт в одной единице `stride` описания (RAW10 — байт, RAW16 — пиксель в 2 байта).
fn bytes_per_stride_unit(format: RawFormat) -> u32 {
    match format {
        RawFormat::Raw10 => 1,
        RawFormat::Raw16 => 2,
    }
}

/// Минимальная длина строки кадра шириной `width` пикселей: RAW10 — 5 байт на 4 пикселя (с округлением вверх).
fn min_row_bytes(format: RawFormat, width: u32) -> u64 {
    match format {
        RawFormat::Raw10 => (u64::from(width) * 10).div_ceil(8),
        RawFormat::Raw16 => u64::from(width) * 2,
    }
}

/// Превращает код возврата `AHardwareBuffer_lock` (отрицательный errno или 0) в смысловую ошибку.
/// `0` сюда не передают: успех обрабатывает вызывающий.
pub fn classify_lock_status(status: i32) -> CpuFrameReadError {
    if status == -libc::EINVAL {
        CpuFrameReadError::LockRejected
    } else {
        CpuFrameReadError::LockFailed { status }
    }
}

#[cfg(test)]
#[path = "cpu_frame_layout_tests.rs"]
mod tests;
