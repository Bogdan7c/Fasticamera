//! Первый кадр новой камеры после ухода потока во время записи: заполнитель перехода дописывает зазор до его метки, и
//! только потом кадр получает место в кольце шагов (sim-04d, найдено на телефоне 20.12.2026).
//!
//! # Почему кадр сначала просматривается, а не достаётся
//! Заполнитель и кадры камеры отправляют работу через ОДНО кольцо шагов. Раньше место для кадра выбиралось до того, как
//! кадр достали из очереди, а уже достав первый кадр новой камеры, рендер запускал заполнитель. Тот занимал то же самое
//! место, запись шага не начиналась («слот кольца ещё занят GPU»), и кадр выбрасывался. Без стабилизации так терялся
//! первый живой кадр новой камеры, со стабилизацией — кадр, выходивший из её окна в этом пробуждении.
//!
//! Теперь следующий кадр просматривается в очереди без выдачи, заполнитель отрабатывает, а место выбирается после него.
//! Если заполнитель занял всё кольцо, кадр ждёт в очереди до следующего пробуждения и не теряется.

use std::time::Instant;

use camera_contract::frame_passport::RawFramePassport;
use frame_journal::record::ActionRecord;
use raw_frame_stream::ViewfinderPeek;
use shell_contract::clock::MonotonicNanos;

use super::super::frame_role::viewfinder_frame_role;
use super::super::journal::loss::camera_facing_of;
use super::super::pipelines::CameraPipelines;
use super::super::video_path::encoder_feed::FeedFrame;
use super::CameraSession;

/// Что делать шагам видео после проверки «не первый ли это кадр новой камеры».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FirstLiveFrame {
    /// Заполнителю больше нечего дописывать перед следующим кадром (или перехода нет): можно выбирать место и шагать.
    StepMayFollow,
    /// Заполнитель ждёт первый кадр, а его ещё нет. Доставать из очереди сейчас нельзя: кадр, пришедший между
    /// просмотром и выдачей, прошёл бы мимо заполнителя. Приход кадра сам разбудит рендер.
    NotArrivedYet,
    /// Потока камеры нет.
    StreamGone,
}

impl CameraSession {
    /// Если заполнитель перехода ждёт первый кадр новой камеры, просматривает очередь: у пришедшего кадра берёт метку и
    /// дописывает все слоты файла строго раньше неё (шаг кадра перезапишет удерживаемую картинку). Вне перехода ничего
    /// не делает.
    pub(super) fn close_filler_gap_before_first_live_frame(
        &mut self,
        pipelines: &CameraPipelines,
        now: MonotonicNanos,
    ) -> FirstLiveFrame {
        if !self.video_path.filler_awaits_first_live_frame() {
            return FirstLiveFrame::StepMayFollow;
        }
        match self.frames.peek_for_vsync(Instant::now()) {
            ViewfinderPeek::NextFrame(passport) => {
                // Кадр серии или вспышки — не видео: шаг его отпустит, границей заполнителя он не служит.
                if viewfinder_frame_role(&passport).is_shown() {
                    self.announce_first_live_frame_to_filler(pipelines, &passport, now);
                }
                FirstLiveFrame::StepMayFollow
            }
            ViewfinderPeek::NoNewFrame => FirstLiveFrame::NotArrivedYet,
            ViewfinderPeek::StreamInactive => FirstLiveFrame::StreamGone,
        }
    }

    /// Сообщает заполнителю метку первого живого кадра и дописывает слоты до неё. Кадр, снятый на паузе записи, границей
    /// не становится: в файле у него нет метки.
    fn announce_first_live_frame_to_filler(
        &mut self,
        pipelines: &CameraPipelines,
        passport: &RawFramePassport,
        now: MonotonicNanos,
    ) {
        let frame = FeedFrame {
            sensor_ts_ns: passport.sensor_timestamp.as_nanos(),
            facing: self.facing_of_camera(&passport.stream.camera),
            stream: self.stream_generation.0,
        };
        if self.video_path.announce_first_live_frame(frame) {
            self.viewfinder.journal().action(ActionRecord::FirstLiveFrame {
                facing: camera_facing_of(frame.facing),
            });
            self.run_transition_filler(pipelines, now);
        }
    }
}
