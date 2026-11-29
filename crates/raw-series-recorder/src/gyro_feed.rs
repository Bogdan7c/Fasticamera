//! Подача гироскопа в серию. `MotionRing` держит всего несколько секунд показаний, поэтому серию
//! нельзя дочитывать в конце: показания переписываются по ходу и из середины длинной серии
//! пропали бы. Рекордер забирает новые показания после каждого кадра и на каждом пустом ожидании.

use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_contract::capture_result::SensorTimestamp;
use raw_series::SeriesWriteError;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{GyroSample, MotionRing};

/// Приёмник показаний (писатель серии; отделён, чтобы подача проверялась без файлов).
pub(crate) trait GyroSink {
    fn append(&mut self, samples: &[GyroSample]) -> Result<(), SeriesWriteError>;
}

impl<FramesSink: raw_series::DurableWrite> GyroSink for raw_series::SeriesWriter<FramesSink> {
    fn append(&mut self, samples: &[GyroSample]) -> Result<(), SeriesWriteError> {
        self.append_gyro(samples)
    }
}

/// Курсор по кольцу показаний: помнит, с какой метки читать дальше.
pub(crate) struct GyroFeed {
    ring: Arc<MotionRing>,
    /// Включительно: с этой метки показания ещё не отданы серии.
    next_from: BoottimeNanos,
}

/// Метки сенсора и гироскопа — одни часы BOOTTIME (метка кадра = `AImage_getTimestamp`).
fn boottime_of(timestamp: SensorTimestamp) -> BoottimeNanos {
    BoottimeNanos::from_nanos(timestamp.as_nanos())
}

impl GyroFeed {
    /// Начинает с запаса до метки первого кадра.
    pub(crate) fn starting_before(
        ring: Arc<MotionRing>,
        first_frame: SensorTimestamp,
        margin_before: Duration,
    ) -> Self {
        Self {
            ring,
            next_from: boottime_of(first_frame).saturating_sub(margin_before),
        }
    }

    /// Отдаёт серии все новые показания, что уже есть в кольце. Метки в серии строго растут:
    /// курсор встаёт на метку после последнего отданного.
    pub(crate) fn pull_new_samples(&mut self, sink: &mut impl GyroSink) -> Result<(), SeriesWriteError> {
        let Some(newest) = self.ring.latest() else {
            return Ok(());
        };
        if newest.time < self.next_from {
            return Ok(());
        }
        let samples = self.ring.samples_between(self.next_from, newest.time);
        let Some(last) = samples.last() else {
            return Ok(());
        };
        let after_last = BoottimeNanos::from_nanos(last.time.as_nanos().saturating_add(1));
        sink.append(&samples)?;
        // Курсор сдвигается только после успешной записи: иначе показания потерялись бы молча.
        self.next_from = after_last;
        Ok(())
    }

    /// Дописывает хвост: ждёт, пока часы гироскопа дойдут до `метка_последнего_кадра + запас`, но не
    /// дольше `timeout` стенного времени и не дольше, чем `should_abort` молчит.
    pub(crate) fn pull_tail(
        &mut self,
        sink: &mut impl GyroSink,
        last_frame: SensorTimestamp,
        margin_after: Duration,
        poll_interval: Duration,
        timeout: Duration,
        should_abort: impl Fn() -> bool,
    ) -> Result<TailOutcome, SeriesWriteError> {
        let margin_nanos = i64::try_from(margin_after.as_nanos()).unwrap_or(i64::MAX);
        let needed_until = BoottimeNanos::from_nanos(boottime_of(last_frame).as_nanos().saturating_add(margin_nanos));
        let deadline = Instant::now() + timeout;
        loop {
            self.pull_new_samples(sink)?;
            if self.ring.latest().is_some_and(|newest| newest.time >= needed_until) {
                return Ok(TailOutcome::Covered);
            }
            if should_abort() {
                // Ждать перестали по команде, а не потому что датчик замолчал: это разные причины.
                return Ok(TailOutcome::CancelledWhileWaiting);
            }
            if Instant::now() >= deadline {
                return Ok(TailOutcome::SensorSilent);
            }
            std::thread::sleep(poll_interval);
        }
    }
}

/// Дописан ли запас гироскопа после последнего кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TailOutcome {
    Covered,
    /// Датчик не дошёл до нужной метки за отведённое время.
    SensorSilent,
    /// Ожидание отменили до срока: про датчик ничего не известно, хвост не дописан.
    CancelledWhileWaiting,
}

#[cfg(test)]
#[path = "gyro_feed_tests.rs"]
mod tests;
