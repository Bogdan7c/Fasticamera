//! Разбор ответа `poll` по sync-fence кадра: готов, сломан или ещё ждём.
//!
//! Вынесено из вызовов NDK (`android/cpu_frame_read.rs`), чтобы правило «ошибочный fence — отказ чтения»
//! проверялось тестами на ПК: ошибка fence, принятая за готовность, дала бы запись мусора под видом кадра.
//!
//! # Что умеет `poll` по sync_file (Linux)
//! `POLLIN` — fence сигнален. Если драйвер завершил fence с ошибкой, `poll` у sync_file всё равно может отдать
//! только `POLLIN`: сам код ошибки (`status < 0`) достаётся лишь ioctl-ом `SYNC_IOC_FILE_INFO`
//! (`sync_fence_info.status`). Его мы здесь не вызываем (лишний системный вызов на каждый кадр серии); поэтому
//! правило ловит всё, что ядро или драйвер отдали через `poll` (`POLLERR`, `POLLNVAL`, `POLLHUP`), и при этом
//! проверяет ошибку РАНЬШЕ готовности: маска `POLLERR | POLLIN` — отказ, а не успех.

/// Что показал один `poll` по fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FencePollReading {
    /// Fence сигнален и без признаков ошибки: буфер можно читать.
    Signaled,
    /// Fence в состоянии ошибки или дескриптор негоден: буфер читать нельзя.
    Failed,
    /// Ни готовности, ни ошибки (таймаут или посторонние биты): ждём дальше до срока.
    Pending,
}

/// Разбирает маску `revents`, которую вернул `poll` (`libc::pollfd::revents`).
pub fn read_poll_events(revents: i16) -> FencePollReading {
    // Ошибка важнее готовности: сигнальный fence с ошибкой отдаёт и POLLIN, и POLLERR.
    // POLLHUP: дескриптор закрыт с той стороны, сигнала уже не будет.
    if revents & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP) != 0 {
        FencePollReading::Failed
    } else if revents & libc::POLLIN != 0 {
        FencePollReading::Signaled
    } else {
        FencePollReading::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pollin_alone_means_signaled() {
        assert_eq!(read_poll_events(libc::POLLIN), FencePollReading::Signaled);
    }

    #[test]
    fn error_together_with_pollin_is_failure_not_success() {
        assert_eq!(read_poll_events(libc::POLLERR | libc::POLLIN), FencePollReading::Failed);
    }

    #[test]
    fn invalid_descriptor_is_failure() {
        assert_eq!(read_poll_events(libc::POLLNVAL), FencePollReading::Failed);
    }

    #[test]
    fn hangup_without_signal_is_failure() {
        assert_eq!(read_poll_events(libc::POLLHUP), FencePollReading::Failed);
    }

    #[test]
    fn empty_mask_keeps_waiting() {
        assert_eq!(read_poll_events(0), FencePollReading::Pending);
    }
}
