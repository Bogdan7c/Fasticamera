//! Факты кадра для стадий стенда (`lab_stages::StageFrameFacts`): поток, номер, выдержка и ISO из паспорта, модель
//! шума ([`noise`]) и движение камеры ([`motion`]) — ровно то, что стадии объявили и попросили.
//!
//! # Владение
//! [`SeriesStageFacts`] живёт в открытой серии (`OpenSeries`) и одна на все стороны: модель шума и движение — свойства
//! кадра, а не набора настроек. Память подачи движения — «прошлый обработанный кадр» — общая: стороны A и B
//! обрабатывают одни и те же кадры по порядку; сторона, пропустившая кадр, всё равно сбрасывает свою память
//! (`Sides::prepare_for_frame`), и ответ к ней не применяется.

pub mod motion;
pub mod noise;

use camera_contract::frame_passport::RawFramePassport;
use camera_motion::{StreamEpoch, StreamKey};
use lab_stages::{MotionDemands, PassportExposure, PlaneOrigin, StageFrameFacts, StageNoise};

use self::motion::{FrameMotionAnswers, StageMotionFeed};
use self::noise::{FrameNoise, SeriesNoise};
use super::alignment::tracker::CurrentFrame;

/// Факты кадра, собранные для стадий (владеют данными; стадиям — взаймы через [`FrameStageFacts::borrowed`]).
#[derive(Debug, Clone, PartialEq)]
pub struct FrameStageFacts {
    stream: StreamKey,
    sequence: camera_contract::frame_passport::FrameSequence,
    exposure: PassportExposure,
    noise: FrameNoise,
    motion: FrameMotionAnswers,
    plane_origin: PlaneOrigin,
}

impl FrameStageFacts {
    /// Факты в форме, которую берут стадии.
    pub fn borrowed(&self) -> StageFrameFacts<'_> {
        StageFrameFacts {
            stream: &self.stream,
            sequence: self.sequence,
            exposure: self.exposure,
            noise: match &self.noise {
                FrameNoise::Resolved(outcome) => StageNoise::Resolved(*outcome),
                FrameNoise::SourceUnavailable(reason) => StageNoise::SourceUnavailable(reason),
            },
            motion: self.motion.borrowed(),
            plane_origin: self.plane_origin,
        }
    }
}

/// Подача фактов стадиям одной серии (см. модуль).
pub struct SeriesStageFacts {
    noise: SeriesNoise,
    motion: StageMotionFeed,
    epoch: StreamEpoch,
    plane_origin: PlaneOrigin,
}

impl SeriesStageFacts {
    /// Подача для серии. `epoch` — поколение потока стенда (то же, что у шва), `plane_origin` — начало полезной
    /// области в буфере (угол плоскости шва).
    pub fn new(noise: SeriesNoise, motion: StageMotionFeed, epoch: StreamEpoch, plane_origin: PlaneOrigin) -> Self {
        Self {
            noise,
            motion,
            epoch,
            plane_origin,
        }
    }

    /// Почему у серии нет модели шума (`None` — есть).
    pub fn noise_problem(&self) -> Option<&str> {
        self.noise.problem()
    }

    /// Факты кадра под спрос стадий на движение.
    pub fn facts_for(&mut self, frame: &CurrentFrame<'_>, demands: MotionDemands) -> FrameStageFacts {
        let motion = self.motion.answers(frame, demands);
        FrameStageFacts {
            stream: StreamKey {
                camera: frame.passport.stream.camera.clone(),
                epoch: self.epoch,
            },
            sequence: frame.passport.sequence,
            exposure: passport_exposure(frame.passport),
            noise: self.noise.resolve(frame.passport),
            motion,
            plane_origin: self.plane_origin,
        }
    }

    /// Сообщает подаче движения, что опорная память начала новый якорь на последнем кадре.
    pub fn note_anchor_restarted(&mut self) {
        self.motion.note_anchor_restarted();
    }

    /// Подача движения (тесты правила памяти).
    #[cfg(test)]
    pub fn motion_feed(&self) -> &StageMotionFeed {
        &self.motion
    }
}

/// Выдержка и ISO из результата кадра (нет результата — оба `None`).
fn passport_exposure(passport: &RawFramePassport) -> PassportExposure {
    let result = passport.capture.details().map(|details| &details.result);
    PassportExposure {
        exposure_time: result.and_then(|result| result.exposure_time),
        iso: result.and_then(|result| result.sensitivity_iso),
    }
}
