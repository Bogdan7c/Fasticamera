//! Реализации портов рекордера для процесса приложения: чтение буфера кадра, свободное место, часы.
//!
//! Рекордер ничего не знает про Android и POSIX — он зовёт эти порты. Здесь единственное место, где они
//! привязаны к платформе:
//! * [`PlatformFrameBytes`] — на Android читает буфер камеры процессором (`CpuFrameRead`), на ПК честно отвечает
//!   «не поддерживается» (ПК собирает crate и гоняет тесты с подставным портом, а не с этим);
//! * [`StatvfsFreeSpace`] — свободное место через `statvfs` (то, что доступно приложению, `f_bavail`);
//! * [`LocalWallClock`] — местное время через `localtime_r`: владелец узнаёт серию по имени в своём часовом поясе.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use raw_frame_stream::RawFrameLease;
use raw_series_recorder::{
    FrameBytes, FrameBytesPort, FrameReadFailure, FreeSpaceError, FreeSpacePort, LocalDateTime, WallClockPort,
    WallClockReading,
};

/// Чтение буфера кадра процессором.
pub struct PlatformFrameBytes {
    /// Сколько ждать acquire-fence кадра (из `RecorderConfig::fence_timeout`).
    #[cfg_attr(
        not(target_os = "android"),
        expect(dead_code, reason = "fence ждёт только Android-реализация")
    )]
    fence_timeout: Duration,
}

impl PlatformFrameBytes {
    pub fn new(fence_timeout: Duration) -> Self {
        Self { fence_timeout }
    }
}

#[cfg(target_os = "android")]
impl FrameBytesPort for PlatformFrameBytes {
    fn with_frame_bytes(
        &self,
        lease: &RawFrameLease,
        visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        let fence = lease.acquire_fence().map_err(|error| FrameReadFailure {
            message: format!("fence кадра не скопирован: {error}"),
        })?;
        // Маппинг живёт только в этой функции: он не `Send`, байты наружу не уходят (контракт порта).
        let mapping = camera_android::CpuFrameRead::lock(lease.hardware_buffer(), Some(&fence), self.fence_timeout)
            .map_err(|error| FrameReadFailure {
                message: error.to_string(),
            })?;
        let row_stride_bytes = u32::try_from(mapping.row_stride_bytes()).map_err(|_| FrameReadFailure {
            message: format!("шаг строки {} байт не помещается в u32", mapping.row_stride_bytes()),
        })?;
        visitor(FrameBytes {
            bytes: mapping.bytes(),
            row_stride_bytes,
            width: mapping.width(),
            height: mapping.height(),
        });
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
impl FrameBytesPort for PlatformFrameBytes {
    fn with_frame_bytes(
        &self,
        _lease: &RawFrameLease,
        _visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        Err(FrameReadFailure {
            message: "чтение буфера кадра процессором поддерживается только на Android".to_owned(),
        })
    }
}

/// Свободное место через `statvfs`.
#[derive(Debug, Default, Clone, Copy)]
pub struct StatvfsFreeSpace;

/// Расширяет целое поле `statvfs` (тип зависит от платформы) до `u64`.
fn widen_to_u64<Field: TryInto<u64>>(field: Field) -> Option<u64> {
    field.try_into().ok()
}

impl FreeSpacePort for StatvfsFreeSpace {
    fn free_bytes(&self, directory: &Path) -> Result<u64, FreeSpaceError> {
        let path = CString::new(directory.as_os_str().as_bytes()).map_err(|_| FreeSpaceError {
            message: format!("путь {} содержит нулевой байт", directory.display()),
        })?;
        // SAFETY: `statvfs` — структура из целых полей, нулевое заполнение — допустимое значение; `path` —
        // нуль-терминированная строка, живущая весь вызов; `stats` — валидное место для записи.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: см. выше.
        let status = unsafe { libc::statvfs(path.as_ptr(), &mut stats) };
        if status != 0 {
            let error = std::io::Error::last_os_error();
            return Err(FreeSpaceError {
                message: format!("statvfs({}): {error}", directory.display()),
            });
        }
        let (Some(blocks), Some(block_size)) = (widen_to_u64(stats.f_bavail), widen_to_u64(stats.f_frsize)) else {
            return Err(FreeSpaceError {
                message: "statvfs вернул размеры, не помещающиеся в u64".to_owned(),
            });
        };
        blocks.checked_mul(block_size).ok_or_else(|| FreeSpaceError {
            message: format!("свободное место {blocks} × {block_size} байт переполняет u64"),
        })
    }
}

/// Стенные часы: местный календарь для имени серии и миллисекунды Unix для манифеста.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalWallClock;

impl WallClockPort for LocalWallClock {
    fn now(&self) -> WallClockReading {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_else(|error| {
            // Часы телефона до 1970 года: не молчим, но и не падаем (серия получит имя от нуля).
            tracing::error!(target: "fasticamera::series", %error, "системные часы раньше эпохи Unix");
            Duration::ZERO
        });
        let unix_millis = i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX);
        let seconds = libc::time_t::try_from(since_epoch.as_secs()).unwrap_or(libc::time_t::MAX);
        WallClockReading {
            local: local_calendar(seconds),
            unix_millis,
        }
    }
}

/// Местный календарь на секунду `seconds`; если часового пояса нет (`localtime_r` отказал) — UTC, с записью в лог.
fn local_calendar(seconds: libc::time_t) -> LocalDateTime {
    // SAFETY: `tm` — структура из целых полей (и указателя имени пояса на некоторых платформах): нулевое
    // заполнение допустимо, `localtime_r` перезапишет её при успехе.
    let mut broken_down: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: оба указателя валидны на время вызова; функция потокобезопасна (`_r`).
    let local = unsafe { libc::localtime_r(&seconds, &mut broken_down) };
    if local.is_null() {
        tracing::error!(target: "fasticamera::series", seconds, "localtime_r отказал: имя серии по UTC");
        // SAFETY: те же условия, что выше.
        let utc = unsafe { libc::gmtime_r(&seconds, &mut broken_down) };
        if utc.is_null() {
            tracing::error!(target: "fasticamera::series", seconds, "gmtime_r тоже отказал: календарь нулевой");
            return LocalDateTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            };
        }
    }
    calendar_of(&broken_down)
}

/// Поля `tm` → календарь рекордера (месяцы `tm` с нуля, годы от 1900).
fn calendar_of(broken_down: &libc::tm) -> LocalDateTime {
    let small = |value: i32| u8::try_from(value).unwrap_or_default();
    LocalDateTime {
        year: u16::try_from(broken_down.tm_year.saturating_add(1900)).unwrap_or_default(),
        month: small(broken_down.tm_mon.saturating_add(1)),
        day: small(broken_down.tm_mday),
        hour: small(broken_down.tm_hour),
        minute: small(broken_down.tm_min),
        second: small(broken_down.tm_sec),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_of_an_existing_directory_is_positive_and_of_a_missing_one_is_an_error() {
        let free = StatvfsFreeSpace
            .free_bytes(&std::env::temp_dir())
            .expect("статистика каталога");
        assert!(free > 0, "в temp-каталоге тестовой машины должно быть место");
        let missing = std::env::temp_dir().join("fasticamera-no-such-directory-for-statvfs");
        let error = StatvfsFreeSpace.free_bytes(&missing).expect_err("каталога нет");
        assert!(error.message.contains("statvfs"), "{error}");
    }

    #[test]
    fn wall_clock_gives_a_plausible_calendar_consistent_with_unix_millis() {
        let reading = LocalWallClock.now();
        assert!(reading.local.year >= 2025, "год {}", reading.local.year);
        assert!((1..=12).contains(&reading.local.month));
        assert!((1..=31).contains(&reading.local.day));
        assert!(reading.local.hour < 24 && reading.local.minute < 60 && reading.local.second < 61);
        // 2025-01-01 в миллисекундах Unix.
        assert!(reading.unix_millis > 1_735_689_600_000);
    }

    #[test]
    fn calendar_conversion_applies_tm_offsets() {
        // SAFETY: нулевая `tm` допустима; поля задаём ниже.
        let mut value: libc::tm = unsafe { std::mem::zeroed() };
        value.tm_year = 126; // 2026
        value.tm_mon = 10; // ноябрь
        value.tm_mday = 29;
        value.tm_hour = 18;
        value.tm_min = 30;
        value.tm_sec = 12;
        assert_eq!(
            calendar_of(&value),
            LocalDateTime {
                year: 2026,
                month: 11,
                day: 29,
                hour: 18,
                minute: 30,
                second: 12
            }
        );
    }
}
