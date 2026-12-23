//! Перевод исходов сбора слота в виды записи `answer_fate` («время железа», sim-11): что стало с каждым ответом
//! видеокарты у его потребителя. Решений не принимает — только называет уже принятые.

use frame_journal::record::{GpuTimeFate, MeteringFate, ShadowsFate};
use gpu_vulkan::gpu_timing::TimestampCollect;
use scene_estimation::exposure::SkippedMeasurement;

use crate::path_timing::StepGpuSample;
use crate::vulkan_backend::camera::exposure::StatisticsIntake;

/// Судьба статистики кадра у двух её потребителей: замера экспозиции и оценки теней шумодава.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StatisticsFates {
    pub(super) metering: MeteringFate,
    pub(super) shadows: ShadowsFate,
}

impl StatisticsFates {
    /// Слот статистику не считал.
    pub(super) const ABSENT: Self = Self {
        metering: MeteringFate::Absent,
        shadows: ShadowsFate::Absent,
    };
    /// Статистика пришла, а чьего она кадра, уже неизвестно: потребителям не отдана.
    pub(super) const DISCARDED: Self = Self {
        metering: MeteringFate::Discarded,
        shadows: ShadowsFate::Discarded,
    };
    /// Итоги слота не прочитались.
    pub(super) const COLLECT_FAILED: Self = Self {
        metering: MeteringFate::CollectFailed,
        shadows: ShadowsFate::CollectFailed,
    };
}

/// Что замер экспозиции сделал со статистикой.
pub(super) fn metering_fate_of(intake: StatisticsIntake) -> MeteringFate {
    match intake {
        StatisticsIntake::Submitted => MeteringFate::Submitted,
        StatisticsIntake::StreamStale => MeteringFate::StreamStale,
        StatisticsIntake::Skipped(SkippedMeasurement::NoPairedExposure) => MeteringFate::NoPairedExposure,
        StatisticsIntake::Skipped(SkippedMeasurement::NoExposureStamp) => MeteringFate::NoExposureStamp,
        StatisticsIntake::Skipped(SkippedMeasurement::MeterBusy) => MeteringFate::MeterBusy,
        StatisticsIntake::AreaUnavailable => MeteringFate::AreaUnavailable,
    }
}

/// Дошло ли время GPU слота: у шага видео — образец стадий, у слота показа — метки кадра.
pub(super) fn gpu_time_fate_of<E>(step: Option<&StepGpuSample>, frame: &Result<TimestampCollect, E>) -> GpuTimeFate {
    if step.is_some() {
        return GpuTimeFate::Accepted;
    }
    match frame {
        Ok(TimestampCollect::Ready(_)) => GpuTimeFate::Accepted,
        Ok(TimestampCollect::NotReady) => GpuTimeFate::NotReady,
        Ok(TimestampCollect::NothingRecorded) => GpuTimeFate::Absent,
        Ok(TimestampCollect::Unsupported) => GpuTimeFate::Unsupported,
        Err(_) => GpuTimeFate::CollectFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_timestamp_outcome_has_its_own_name() {
        let fate = |frame: Result<TimestampCollect, ()>| gpu_time_fate_of(None, &frame);
        assert_eq!(fate(Ok(TimestampCollect::NotReady)), GpuTimeFate::NotReady);
        assert_eq!(fate(Ok(TimestampCollect::NothingRecorded)), GpuTimeFate::Absent);
        assert_eq!(fate(Ok(TimestampCollect::Unsupported)), GpuTimeFate::Unsupported);
        assert_eq!(fate(Err(())), GpuTimeFate::CollectFailed);
    }
}
