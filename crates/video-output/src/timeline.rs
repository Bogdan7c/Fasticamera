//! Единая временная шкала `Pause / Resume` для видео и звука в шкале `CLOCK_BOOTTIME`.
//!
//! Во время паузы суммарный сдвиг `accumulated_paused_ns` увеличивается на длительность
//! паузы. После возобновления записи каждая метка времени сдвигается на `-accumulated_paused_ns`,
//! чтобы плееры видели непрерывный клип без скачков и рассинхрона между дорожками.

use shell_contract::clock::BoottimeNanos;
use thiserror::Error;

/// Ошибка управления паузой временной шкалы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TimelineError {
    /// Запись ещё не запущена.
    #[error("временная шкала ещё не запущена")]
    NotStarted,
    /// Уже на паузе (повторный `pause`).
    #[error("запись уже находится на паузе")]
    AlreadyPaused,
    /// Попытка `resume`, когда паузы нет.
    #[error("нельзя возобновить запись без активной паузы")]
    NotPaused,
    /// Время отступило назад относительно начала паузы или записи.
    #[error("некорректная метка времени (часы отступили назад)")]
    ClockWentBackwards,
}

/// Результат преобразования метки времени кадра через [`PauseTimeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampMapping {
    /// Запись сейчас на паузе — кадр отбрасывается.
    PausedDrop,
    /// Скорректированная метка времени для кодера (`CLOCK_BOOTTIME - total_paused_offset_ns`).
    Adjusted(BoottimeNanos),
    /// Метка не монотонна относительно последнего принятого кадра (или не на старте).
    NonMonotonicRejected {
        /// Метка после вычитания пауз.
        candidate_ns: i64,
        /// Последняя уже принятая метка.
        last_ns: i64,
    },
}

/// Учёт пауз и монотонности PTS в наносекундах шкалы `CLOCK_BOOTTIME`.
#[derive(Debug, Clone, Default)]
pub struct PauseTimeline {
    started_at_ns: Option<i64>,
    active_pause_start_ns: Option<i64>,
    accumulated_paused_ns: i64,
    last_emitted_pts_ns: Option<i64>,
}

impl PauseTimeline {
    /// Создаёт неактивную временную шкалу.
    pub fn new() -> Self {
        Self::default()
    }

    /// Фиксирует старт активной записи.
    pub fn start(&mut self, now: BoottimeNanos) {
        self.started_at_ns = Some(now.as_nanos());
        self.active_pause_start_ns = None;
        self.accumulated_paused_ns = 0;
        self.last_emitted_pts_ns = None;
    }

    /// Ставит шкалу на паузу в момент `now`.
    pub fn pause(&mut self, now: BoottimeNanos) -> Result<(), TimelineError> {
        let Some(started_ns) = self.started_at_ns else {
            return Err(TimelineError::NotStarted);
        };
        if self.active_pause_start_ns.is_some() {
            return Err(TimelineError::AlreadyPaused);
        }
        if now.as_nanos() < started_ns {
            return Err(TimelineError::ClockWentBackwards);
        }
        self.active_pause_start_ns = Some(now.as_nanos());
        Ok(())
    }

    /// Снимает паузу в момент `now` и возвращает накопленное смещение в наносекундах.
    pub fn resume(&mut self, now: BoottimeNanos) -> Result<i64, TimelineError> {
        if self.started_at_ns.is_none() {
            return Err(TimelineError::NotStarted);
        }
        let Some(pause_start_ns) = self.active_pause_start_ns else {
            return Err(TimelineError::NotPaused);
        };
        let now_ns = now.as_nanos();
        if now_ns < pause_start_ns {
            return Err(TimelineError::ClockWentBackwards);
        }
        let delta_ns = now_ns.saturating_sub(pause_start_ns);
        self.accumulated_paused_ns = self.accumulated_paused_ns.saturating_add(delta_ns);
        self.active_pause_start_ns = None;
        Ok(self.accumulated_paused_ns)
    }

    /// Текущее накопленное смещение пауз (для уже завершённых пауз), нс.
    pub const fn total_paused_offset_ns(&self) -> i64 {
        self.accumulated_paused_ns
    }

    /// Находится ли шкала сейчас на паузе.
    pub const fn is_paused(&self) -> bool {
        self.active_pause_start_ns.is_some()
    }

    /// Пересчитывает `SENSOR_TIMESTAMP` видеокадра с учётом пауз и проверяет строгую монотонность.
    pub fn map_video_timestamp_ns(&mut self, sensor_timestamp: BoottimeNanos) -> TimestampMapping {
        if self.started_at_ns.is_none() || self.active_pause_start_ns.is_some() {
            return TimestampMapping::PausedDrop;
        }
        let candidate_ns = sensor_timestamp.as_nanos().saturating_sub(self.accumulated_paused_ns);
        if let Some(last_ns) = self.last_emitted_pts_ns
            && candidate_ns <= last_ns
        {
            return TimestampMapping::NonMonotonicRejected { candidate_ns, last_ns };
        }
        self.last_emitted_pts_ns = Some(candidate_ns);
        TimestampMapping::Adjusted(BoottimeNanos::from_nanos(candidate_ns))
    }

    /// Длительность активной записи без времени в паузах, микросекунды.
    pub fn active_duration_us(&self, now: BoottimeNanos) -> u64 {
        let Some(started_ns) = self.started_at_ns else {
            return 0;
        };
        let effective_end_ns = self.active_pause_start_ns.unwrap_or(now.as_nanos());
        let elapsed_ns = effective_end_ns
            .saturating_sub(started_ns)
            .saturating_sub(self.accumulated_paused_ns);
        if elapsed_ns <= 0 {
            0
        } else {
            (elapsed_ns as u64) / 1_000
        }
    }
}
