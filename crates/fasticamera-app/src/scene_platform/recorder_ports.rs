//! Порты рекордера сцены, зависящие от ОС: свободное место накопителя и часы. Остальные порты рекордера
//! (накопитель кадров, потери потока, нагрев, описания камер) берутся готовыми у их владельцев.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use raw_series_recorder::{ClockPort, ClockReading, FreeSpaceError, FreeSpacePort};
use shell_contract::clock::BoottimeNanos;

use crate::clock_offset::SystemClocks;

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Свободное место через `statvfs`: то, что доступно приложению (`f_bavail`), а не всё свободное на разделе.
#[derive(Debug, Default, Clone, Copy)]
pub struct StatvfsFreeSpace;

/// Расширяет целое поле `statvfs` (его тип зависит от платформы) до `u64`.
fn widen_to_u64<Field: TryInto<u64>>(field: Field) -> Option<u64> {
    field.try_into().ok()
}

impl FreeSpacePort for StatvfsFreeSpace {
    fn free_bytes(&self, directory: &Path) -> Result<u64, FreeSpaceError> {
        let path = CString::new(directory.as_os_str().as_bytes()).map_err(|_| FreeSpaceError {
            message: format!("путь {} содержит нулевой байт", directory.display()),
        })?;
        // SAFETY: `statvfs` — структура из целых полей, нулевое заполнение для неё допустимо.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` — нуль-терминированная строка, живущая весь вызов; `stats` — валидное место для записи.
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

/// Часы сцены: единая шкала `CLOCK_BOOTTIME` (по ней идут кадры, датчики и звук) и стенное время для манифеста.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSceneClock;

impl ClockPort for SystemSceneClock {
    fn now(&self) -> ClockReading {
        let boottime = SystemClocks::now_boottime().unwrap_or_else(|error| {
            // Без шкалы сцены ничего не склеить, но сам вызов не падает: ноль заметен в манифесте как явный сбой.
            tracing::error!(target: LOG_TARGET, %error, "часы CLOCK_BOOTTIME не прочитаны: время сцены нулевое");
            BoottimeNanos::from_nanos(0)
        });
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_else(|error| {
            tracing::error!(target: LOG_TARGET, %error, "системные часы раньше эпохи Unix");
            std::time::Duration::ZERO
        });
        ClockReading {
            boottime,
            unix_millis: i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX),
        }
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
    fn scene_clock_gives_a_boottime_that_advances_and_a_plausible_unix_time() {
        let first = SystemSceneClock.now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = SystemSceneClock.now();
        assert!(
            second.boottime.as_nanos() > first.boottime.as_nanos(),
            "шкала идёт вперёд"
        );
        assert!(first.boottime.as_nanos() > 0, "часы прочитались");
        // 2025-01-01 в миллисекундах Unix.
        assert!(first.unix_millis > 1_735_689_600_000);
    }
}
