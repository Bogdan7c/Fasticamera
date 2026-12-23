//! Потери кадров (`event frame_lost`), события сбоев и действия потока рендера (`action`).
//!
//! Событие отдаётся в точке, где сбой случился, с ключами, которые там РЕАЛЬНО известны: `seq` у вытесненного из
//! очереди кадра нет (его знает только очередь камеры) — инструмент свяжет его по `sensor_ns` через `camera_frame`.
//!
//! Потерю камеры (`frame_lost{camera_lost}`) этот модуль НЕ отдаёт: её отдаёт владелец — `raw-frame-stream`
//! (иначе она считалась бы дважды).

use camera_contract::geometry::PixelRect;
use camera_contract::ids::LensFacing;
use frame_journal::JournalSink;
use frame_journal::record::{ActionRecord, BaseRecord, CameraFacing, EventRecord, FrameLostReason};
use shell_contract::video_probe::VideoProbeDropReason;

use super::RenderJournal;

/// Насколько должен измениться коэффициент зума, чтобы запись `zoom` повторилась (меньшие колебания — шум
/// пересчёта кадрирования, а не действие человека).
const ZOOM_REPORT_EPSILON: f32 = 0.001;

/// Потерянный кадр: причина и ключи, известные тому, кто потерю заметил. Ключи, которых нет, остаются пустыми.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct FrameLoss {
    reason: FrameLostReason,
    seq: Option<u64>,
    sensor_ns: Option<i64>,
    pts_ns: Option<i64>,
}

impl FrameLoss {
    /// Потеря по причине `reason`, пока без ключей.
    pub(in crate::vulkan_backend::camera) fn new(reason: FrameLostReason) -> Self {
        Self {
            reason,
            seq: None,
            sensor_ns: None,
            pts_ns: None,
        }
    }

    /// Номер кадра (наш `FrameSequence`).
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn with_seq(mut self, seq: u64) -> Self {
        self.seq = Some(seq);
        self
    }

    /// Метка сенсора кадра.
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn with_sensor_ns(mut self, sensor_ns: i64) -> Self {
        self.sensor_ns = Some(sensor_ns);
        self
    }

    /// Метка файла, под которой кадр должен был лечь в кодер.
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn with_pts_ns(mut self, pts_ns: i64) -> Self {
        self.pts_ns = Some(pts_ns);
        self
    }
}

/// Причина пропуска видеопробы → причина потери журнала. `None` — потеря камеры: её отдаёт `raw-frame-stream`.
pub(in crate::vulkan_backend::camera) fn frame_lost_reason_of(reason: VideoProbeDropReason) -> Option<FrameLostReason> {
    match reason {
        VideoProbeDropReason::CameraLost => None,
        VideoProbeDropReason::EncoderBusy => Some(FrameLostReason::EncoderBusy),
        VideoProbeDropReason::EncoderError => Some(FrameLostReason::EncoderError),
        VideoProbeDropReason::ViewfinderOverflow => Some(FrameLostReason::QueueOverflow),
        VideoProbeDropReason::RenderNotLive => Some(FrameLostReason::RenderNotLive),
        VideoProbeDropReason::NonMonotonic => Some(FrameLostReason::NonMonotonic),
    }
}

/// Сторона камеры в словаре журнала.
pub(in crate::vulkan_backend::camera) fn camera_facing_of(facing: LensFacing) -> CameraFacing {
    match facing {
        LensFacing::Back => CameraFacing::Back,
        LensFacing::Front => CameraFacing::Front,
        LensFacing::External => CameraFacing::External,
    }
}

/// Коэффициент зума применённого кадрирования: во сколько раз окно `crop` уже всей области кадра `valid_area`
/// (по ширине). Окно нулевой ширины даёт неконечное число — такое значение отдавать нельзя, `note_zoom_applied` его отсеет.
pub(in crate::vulkan_backend::camera) fn zoom_ratio_of(valid_area: PixelRect, crop: PixelRect) -> f32 {
    valid_area.size.width as f32 / crop.size.width as f32
}

/// Событие сбоя через приёмник (для владельцев, у которых нет `RenderJournal`: правила видеопробы, стабилизатор).
pub(in crate::vulkan_backend::camera) fn emit_event(sink: &JournalSink, event: EventRecord) {
    sink.emit_base(|| BaseRecord::Event(event));
}

/// Потеря кадра через приёмник (для владельцев без `RenderJournal`: правила видеопробы).
pub(in crate::vulkan_backend::camera) fn emit_frame_lost(sink: &JournalSink, loss: FrameLoss) {
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::FrameLost {
            reason: loss.reason,
            seq: loss.seq,
            sensor_ns: loss.sensor_ns,
            pts_ns: loss.pts_ns,
            lost_frames: None,
            frame_number: None,
            // Эти потери приходят с пути кадра от камеры: очередь камеры и кодер, названного места у них нет.
            place: None,
        })
    });
}

/// Нужно ли отдавать зум `ratio` после `last`: только конечное число и только заметное изменение.
fn zoom_is_worth_reporting(last: Option<f32>, ratio: f32) -> bool {
    ratio.is_finite() && last.is_none_or(|previous| (ratio - previous).abs() >= ZOOM_REPORT_EPSILON)
}

impl RenderJournal {
    /// Кадр потерян.
    pub(in crate::vulkan_backend::camera) fn frame_lost(&self, loss: FrameLoss) {
        emit_frame_lost(&self.sink, loss);
    }

    /// Событие сбоя.
    pub(in crate::vulkan_backend::camera) fn event(&self, event: EventRecord) {
        emit_event(&self.sink, event);
    }

    /// Действие, замеченное потоком рендера.
    pub(in crate::vulkan_backend::camera) fn action(&self, action: ActionRecord) {
        self.sink.emit_base(|| BaseRecord::Action(action));
    }

    /// Применённое кадрирование дало коэффициент зума `ratio` (во сколько раз окно уже всей области кадра): запись
    /// `zoom` — только при заметном изменении. Последнее значение запоминается лишь отданным: включённый посреди
    /// записи журнал получит зум с первого же кадра.
    pub(in crate::vulkan_backend::camera) fn note_zoom_applied(&mut self, ratio: f32) {
        if !self.is_active() || !zoom_is_worth_reporting(self.last_zoom_ratio, ratio) {
            return;
        }
        self.last_zoom_ratio = Some(ratio);
        self.action(ActionRecord::Zoom { ratio });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_camera_loss_is_left_to_its_owner() {
        let all = [
            VideoProbeDropReason::CameraLost,
            VideoProbeDropReason::EncoderBusy,
            VideoProbeDropReason::EncoderError,
            VideoProbeDropReason::ViewfinderOverflow,
            VideoProbeDropReason::RenderNotLive,
            VideoProbeDropReason::NonMonotonic,
        ];
        let mapped: Vec<Option<FrameLostReason>> = all.into_iter().map(frame_lost_reason_of).collect();
        assert_eq!(
            mapped,
            vec![
                None,
                Some(FrameLostReason::EncoderBusy),
                Some(FrameLostReason::EncoderError),
                Some(FrameLostReason::QueueOverflow),
                Some(FrameLostReason::RenderNotLive),
                Some(FrameLostReason::NonMonotonic),
            ]
        );
    }

    #[test]
    fn zoom_is_reported_when_finite_and_changed_noticeably() {
        assert!(zoom_is_worth_reporting(None, 1.0), "первый зум отдаётся");
        assert!(
            !zoom_is_worth_reporting(Some(2.0), 2.0 + ZOOM_REPORT_EPSILON / 10.0),
            "шум не отдаётся"
        );
        assert!(zoom_is_worth_reporting(Some(2.0), 2.5), "настоящее изменение отдаётся");
        assert!(!zoom_is_worth_reporting(None, f32::NAN), "NaN в JSON стал бы null");
        assert!(!zoom_is_worth_reporting(Some(1.0), f32::INFINITY));
    }

    #[test]
    fn zoom_ratio_is_the_width_ratio_and_a_zero_window_is_not_reportable() {
        use camera_contract::geometry::PixelSize;
        let full = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize {
                width: 4000,
                height: 3000,
            },
        };
        let half = PixelRect {
            left: 1000,
            top: 750,
            size: PixelSize {
                width: 2000,
                height: 1500,
            },
        };
        let empty = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize { width: 0, height: 0 },
        };
        assert!((zoom_ratio_of(full, half) - 2.0).abs() < f32::EPSILON);
        assert!((zoom_ratio_of(full, full) - 1.0).abs() < f32::EPSILON);
        assert!(!zoom_ratio_of(full, empty).is_finite());
    }

    #[test]
    fn facing_keeps_its_name() {
        assert_eq!(camera_facing_of(LensFacing::Back), CameraFacing::Back);
        assert_eq!(camera_facing_of(LensFacing::Front), CameraFacing::Front);
        assert_eq!(camera_facing_of(LensFacing::External), CameraFacing::External);
    }
}
