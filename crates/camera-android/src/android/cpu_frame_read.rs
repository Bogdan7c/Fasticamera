//! Чтение буфера кадра процессором: `AHardwareBuffer_lock` на время, пока жив [`CpuFrameMapping`].
//!
//! Нужно сборке REC (запись серий RAW на диск): байты кадра берутся из буфера камеры как есть.
//! Раскладку (шаг строки, длину) считает нейтральный [`crate::cpu_frame_layout`]; здесь только
//! вызовы NDK, ожидание fence и разблокировка.
//!
//! # Fence кадра
//! `AHardwareBuffer_lock` принимает fd fence-а, но документация NDK не говорит, закроет ли его
//! вызов, а потерять владение или закрыть чужой fd дважды нельзя. Поэтому fence мы ждём сами
//! (`poll`), а в `lock` передаём `-1`: дескриптор остаётся у владельца ([`GpuWaitFence`]) и
//! закрывается ровно один раз его `Drop`.
//!
//! # Пределы
//! Буфер должен быть создан с `CPU_READ_RARELY` (поток кадров решил читать процессором: тумблер «RAW Scene», E100).
//! Пока жив [`CpuFrameMapping`], буфер не должен возвращаться камере: заимствование
//! [`BorrowedHardwareBuffer`] привязывает отображение ко времени жизни лизинга кадра.

use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use camera_contract::raw_format::RawFormat;
use camera_ndk_sys as ndk;
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;
use shell_contract::sync_fence::GpuWaitFence;

use crate::cpu_frame_layout::{BufferDescription, CpuFrameLayout, CpuFrameReadError, classify_lock_status};
use crate::fence_poll::{FencePollReading, read_poll_events};
use crate::tags;

const LOG_TARGET: &str = "fasticamera::camera::cpu_read";

/// Точка входа чтения буфера кадра процессором.
pub struct CpuFrameRead;

impl CpuFrameRead {
    /// Блокирует буфер для чтения процессором и отдаёт его байты.
    ///
    /// * `acquire` — acquire-fence кадра (`None` или уже сигнальный — ждать нечего). Fence остаётся у
    ///   вызывающего (его закроет `Drop`), здесь он только ожидается.
    /// * `fence_timeout` — сколько ждать сигнала fence-а; дольше — [`CpuFrameReadError::FenceTimeout`].
    ///
    /// Ошибки различимы: буфер без CPU-usage, отказ `lock` (`EINVAL` и прочие коды), неизвестный формат
    /// или описание, таймаут fence-а. Ни одна не молчит.
    pub fn lock<'buffer>(
        buffer: BorrowedHardwareBuffer<'buffer>,
        acquire: Option<&GpuWaitFence>,
        fence_timeout: Duration,
    ) -> Result<CpuFrameMapping<'buffer>, CpuFrameReadError> {
        let raw_buffer = buffer.as_ptr().as_ptr().cast::<ndk::AHardwareBuffer>();
        let mut description = ndk::AHardwareBuffer_Desc::default();
        // SAFETY: буфер жив на `'buffer` (контракт `BorrowedHardwareBuffer`); `description` — валидное место.
        unsafe { ndk::AHardwareBuffer_describe(raw_buffer, &mut description) };
        let layout = CpuFrameLayout::from_description(&BufferDescription {
            format_code: description.format,
            width: description.width,
            height: description.height,
            stride: description.stride,
            usage: description.usage,
        })?;

        if let Some(fence) = acquire {
            wait_for_fence(fence, fence_timeout)?;
        }

        let mut address: *mut c_void = ptr::null_mut();
        // SAFETY: буфер жив; fence -1 — писатель уже закончил (мы дождались fence выше), владение fd
        // не передаётся; прямоугольник null = весь буфер; `address` — валидное место.
        let status = unsafe {
            ndk::AHardwareBuffer_lock(raw_buffer, tags::USAGE_CPU_READ_RARELY, -1, ptr::null(), &mut address)
        };
        if status != 0 {
            return Err(classify_lock_status(status));
        }
        let Some(address) = NonNull::new(address.cast::<u8>()) else {
            // Буфер заблокирован, но адреса нет: снимаем блокировку, чтобы не оставить её висеть.
            unlock_logging_failure(raw_buffer);
            return Err(CpuFrameReadError::NullAddress);
        };
        Ok(CpuFrameMapping {
            buffer,
            address,
            layout,
        })
    }
}

/// Заблокированный для чтения буфер кадра. Разблокируется в `Drop`.
#[derive(Debug)]
pub struct CpuFrameMapping<'buffer> {
    buffer: BorrowedHardwareBuffer<'buffer>,
    address: NonNull<u8>,
    layout: CpuFrameLayout,
}

impl CpuFrameMapping<'_> {
    /// Байты кадра как их отдала камера: `шаг строки × высота` (RAW10 упакованный, со stride буфера).
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `lock` успешен и держится, пока жив `self`; область `byte_len` посчитана из описания
        // буфера (шаг × высота) и принадлежит ему целиком; писателей нет (камера отдала кадр, буфер у нас).
        unsafe { std::slice::from_raw_parts(self.address.as_ptr(), self.layout.byte_len()) }
    }

    /// Шаг между началами строк в байтах.
    pub fn row_stride_bytes(&self) -> usize {
        self.layout.row_stride_bytes()
    }

    pub fn width(&self) -> u32 {
        self.layout.width()
    }

    pub fn height(&self) -> u32 {
        self.layout.height()
    }

    pub fn format(&self) -> RawFormat {
        self.layout.format()
    }
}

impl Drop for CpuFrameMapping<'_> {
    fn drop(&mut self) {
        unlock_logging_failure(self.buffer.as_ptr().as_ptr().cast::<ndk::AHardwareBuffer>());
    }
}

/// Разблокирует буфер; отказ не прячем, а пишем в лог (из `Drop` вернуть ошибку нельзя).
fn unlock_logging_failure(raw_buffer: *mut ndk::AHardwareBuffer) {
    // SAFETY: буфер заблокирован нашим `lock`; fence не нужен (`null` — ждать синхронно).
    let status = unsafe { ndk::AHardwareBuffer_unlock(raw_buffer, ptr::null_mut()) };
    if status != 0 {
        tracing::error!(target: LOG_TARGET, status, "AHardwareBuffer_unlock отказал: блокировка могла остаться");
    }
}

/// Ждёт сигнала fence-а не дольше `timeout`. Сигнальный fence возвращается сразу.
fn wait_for_fence(fence: &GpuWaitFence, timeout: Duration) -> Result<(), CpuFrameReadError> {
    let Some(sync_fd) = fence.as_sync_fd() else {
        return Ok(());
    };
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        // `poll` принимает миллисекунды в `c_int`: длиннее потолка укорачиваем, цикл дождёт остаток.
        let timeout_ms = i32::try_from(remaining.as_millis()).unwrap_or(i32::MAX);
        let mut poll_fd = libc::pollfd {
            fd: sync_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll_fd` — один валидный элемент массива длины 1; fd жив, пока жив `fence`.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
        if ready > 0 {
            match read_poll_events(poll_fd.revents) {
                FencePollReading::Signaled => return Ok(()),
                // Ошибка fence — отказ чтения: кадр станет названным пропуском, а не «записанным мусором».
                FencePollReading::Failed => {
                    return Err(CpuFrameReadError::FenceInErrorState {
                        revents: poll_fd.revents,
                    });
                }
                // Посторонние биты без сигнала: ждём дальше до срока.
                FencePollReading::Pending => {
                    if Instant::now() >= deadline {
                        return Err(CpuFrameReadError::FenceTimeout {
                            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                        });
                    }
                    continue;
                }
            }
        }
        if ready == 0 {
            if Instant::now() >= deadline {
                return Err(CpuFrameReadError::FenceTimeout {
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                });
            }
            continue;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno != libc::EINTR {
            return Err(CpuFrameReadError::FenceWaitFailed { errno });
        }
    }
}
