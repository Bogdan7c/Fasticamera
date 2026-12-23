//! Кадр, вытесненный из очереди видоискателя, когда кодера нет (взведённый путь без записи, RAW-сцена).
//!
//! Шага видео у такого кадра не будет, а `camera_frame` его уже назвал, поэтому при включённом журнале он пишется
//! потерей `queue_overflow` с полным ключом («время железа», sim-11): порт обязан знать, какие кадры телефон не взял в
//! обработку, и внутри записи, и вне её. Для файла это по-прежнему не потеря: видеопроба считает такое вытеснение
//! отдельно, «вне записи».

use frame_journal::record::FrameLostReason;
use raw_frame_stream::OverflowedFrame;

use super::super::journal::loss::FrameLoss;
use super::CameraSession;

impl CameraSession {
    /// Вытеснен кадр, а кодера нет: считается «вне записи» и называется в журнале.
    pub(super) fn note_overflow_without_encoder(&mut self, evicted: &OverflowedFrame) {
        self.viewfinder
            .video_probe_mut()
            .note_queue_overflow_outside_recording();
        self.viewfinder.journal().frame_lost(
            FrameLoss::new(FrameLostReason::QueueOverflow)
                .with_seq(evicted.sequence)
                .with_sensor_ns(evicted.sensor_timestamp_ns),
        );
    }
}
