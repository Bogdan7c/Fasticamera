//! Кадр, вытесненный из очереди видоискателя, пока RAW-сцена идёт без кодера (sim-04d, пункт 2).
//!
//! Во время сцены записи нет, поэтому вытеснение раньше считалось только счётчиком «вне записи», а журнал молчал: кадр,
//! который `camera_frame` назвал, пропадал между камерой и шагом без следа. В сцене каждый кадр должен иметь судьбу,
//! поэтому здесь вытеснение пишется потерей `queue_overflow` с меткой сенсора кадра. Вне сцены и без записи (обычный
//! видоискатель с взведённым путём) поведение прежнее: только счётчик, потому что там потеря кадра предпросмотра —
//! не потеря результата.

use raw_frame_stream::OverflowedFrame;

use super::super::journal::loss::FrameLoss;
use super::CameraSession;
use frame_journal::record::FrameLostReason;

impl CameraSession {
    /// Идёт ли сейчас RAW-сцена (запрос границы принят, сцена не закончилась).
    fn raw_scene_is_running(&self) -> bool {
        self.scene.running_request().is_some()
    }

    /// Вытеснен кадр, а кодера нет. Всегда считает «вне записи»; в RAW-сцене дополнительно называет потерю в журнале.
    pub(super) fn note_overflow_without_encoder(&mut self, evicted: &OverflowedFrame) {
        self.viewfinder
            .video_probe_mut()
            .note_queue_overflow_outside_recording();
        if self.raw_scene_is_running() {
            self.viewfinder
                .journal()
                .frame_lost(FrameLoss::new(FrameLostReason::QueueOverflow).with_sensor_ns(evicted.sensor_timestamp_ns));
        }
    }
}
