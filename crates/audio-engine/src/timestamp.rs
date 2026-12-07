//! Шкала времени `CLOCK_BOOTTIME` и калиброванный сдвиг для «Вендорской» vs «Своей» аудиосистемы.

/// Калиброванная политика меток времени для активного аудиопотока.
///
/// По замерам `00` на OnePlus 11 (`CPH2447`) оба бэкенда (`AAudio UNPROCESSED` в
/// `PERFORMANCE_MODE_NONE` и `AudioRecord TIMEBASE_BOOTTIME`) совпадают с `SENSOR_TIMESTAMP`
/// в пределах `±11 мс` при `clock_offset_ns = 0`. Поле оставлено явным для тонкой калибровки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioClockPolicy {
    /// Добавляемый сдвиг к метке времени аудиочанка в наносекундах (может быть отрицательным).
    pub clock_offset_ns: i64,
}

impl AudioClockPolicy {
    /// Создаёт политику с заданным калибровочным сдвигом.
    pub const fn new(clock_offset_ns: i64) -> Self {
        Self { clock_offset_ns }
    }

    /// Вычисляет абсолютную метку `CLOCK_BOOTTIME` начала записи (`frame 0`) по якорю.
    pub fn anchor_boottime_ns(frame_position: i64, time_ns: i64, sample_rate_hz: u32) -> Option<i64> {
        if sample_rate_hz == 0 || frame_position < 0 || time_ns <= 0 {
            return None;
        }
        let offset_ns = (i128::from(frame_position).saturating_mul(1_000_000_000)) / i128::from(sample_rate_hz);
        i64::try_from(i128::from(time_ns).saturating_sub(offset_ns)).ok()
    }

    /// Пересчитывает сырую метку `CLOCK_BOOTTIME` аудиочанка в `PTS` дорожки (мкс)
    /// с учётом калибровочного сдвига и накопленной длительности пауз.
    pub fn chunk_pts_us(self, raw_boottime_ns: i64, total_paused_offset_ns: i64) -> i64 {
        let calibrated_ns = raw_boottime_ns.saturating_add(self.clock_offset_ns);
        calibrated_ns.saturating_sub(total_paused_offset_ns) / 1_000
    }
}
