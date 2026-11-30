//! Окно серии: какие кадры потока входят в серию, а какие уже за её границей.
//!
//! Окно считается только по данным потока (сквозной номер и метка СЕНСОРА первого кадра), не по
//! стенным часам: так серия покрывает заказанные секунды сцены, даже когда запись тормозит.

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;

use crate::request::SeriesTarget;

/// Где кадр относительно окна серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowPlace {
    Inside,
    /// Кадр за границей: серия закрыта, кадр в неё не входит и не считается потерей.
    Beyond,
}

/// Окно серии, зафиксированное по первому кадру.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SeriesWindow {
    first_sequence: FrameSequence,
    first_timestamp: SensorTimestamp,
    target: SeriesTarget,
}

impl SeriesWindow {
    pub(crate) fn opened_by(
        first_sequence: FrameSequence,
        first_timestamp: SensorTimestamp,
        target: SeriesTarget,
    ) -> Self {
        Self {
            first_sequence,
            first_timestamp,
            target,
        }
    }

    /// Входит ли кадр с таким номером и меткой в серию.
    pub(crate) fn place_of(&self, sequence: FrameSequence, timestamp: SensorTimestamp) -> WindowPlace {
        let inside = match self.target {
            // Метка раньше первой (не бывает у живой камеры) считается внутри: терять её нельзя.
            SeriesTarget::ByDuration(duration) => timestamp
                .duration_since(self.first_timestamp)
                .is_none_or(|elapsed| elapsed < duration),
            SeriesTarget::ByFrames(count) => sequence.0 < self.first_sequence.0.saturating_add(u64::from(count.get())),
        };
        if inside {
            WindowPlace::Inside
        } else {
            WindowPlace::Beyond
        }
    }

    /// Этот ли кадр открыл серию. Потеря камеры перед ним случилась ДО серии и в её счёт не входит.
    pub(crate) fn is_opened_by(&self, sequence: FrameSequence) -> bool {
        sequence == self.first_sequence
    }

    /// Все кадры окна уже учтены (записаны или названы пропуском)? Только для длины в кадрах:
    /// длина во времени без кадра за границей закончиться не может.
    pub(crate) fn is_fully_accounted(&self, accounted_frames: u64) -> bool {
        match self.target {
            SeriesTarget::ByFrames(count) => accounted_frames >= u64::from(count.get()),
            SeriesTarget::ByDuration(_) => false,
        }
    }

    pub(crate) fn first_timestamp(&self) -> SensorTimestamp {
        self.first_timestamp
    }

    pub(crate) fn target(&self) -> SeriesTarget {
        self.target
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::Duration;

    use super::*;

    fn stamp(millis: i64) -> SensorTimestamp {
        SensorTimestamp::from_nanos(millis * 1_000_000)
    }

    #[test]
    fn duration_boundary_is_exclusive() {
        let window = SeriesWindow::opened_by(
            FrameSequence(10),
            stamp(1_000),
            SeriesTarget::ByDuration(Duration::from_millis(100)),
        );
        assert_eq!(window.place_of(FrameSequence(10), stamp(1_000)), WindowPlace::Inside);
        assert_eq!(window.place_of(FrameSequence(16), stamp(1_099)), WindowPlace::Inside);
        assert_eq!(
            window.place_of(FrameSequence(17), stamp(1_100)),
            WindowPlace::Beyond,
            "ровно на границе кадр уже снаружи"
        );
        assert_eq!(window.place_of(FrameSequence(30), stamp(2_000)), WindowPlace::Beyond);
    }

    #[test]
    fn frame_count_boundary_is_exclusive() {
        let count = NonZeroU32::new(3).expect("три");
        let window = SeriesWindow::opened_by(FrameSequence(10), stamp(0), SeriesTarget::ByFrames(count));
        assert_eq!(window.place_of(FrameSequence(12), stamp(99_999)), WindowPlace::Inside);
        assert_eq!(window.place_of(FrameSequence(13), stamp(0)), WindowPlace::Beyond);
    }

    #[test]
    fn only_frame_count_can_be_fully_accounted() {
        let count = NonZeroU32::new(3).expect("три");
        let by_frames = SeriesWindow::opened_by(FrameSequence(0), stamp(0), SeriesTarget::ByFrames(count));
        assert!(!by_frames.is_fully_accounted(2));
        assert!(by_frames.is_fully_accounted(3));
        let by_duration = SeriesWindow::opened_by(
            FrameSequence(0),
            stamp(0),
            SeriesTarget::ByDuration(Duration::from_secs(1)),
        );
        assert!(!by_duration.is_fully_accounted(1_000));
    }
}
