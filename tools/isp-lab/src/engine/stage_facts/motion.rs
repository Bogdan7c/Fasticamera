//! Движение камеры для стадий стенда: «как прошлый обработанный кадр лёг на этот» — ответ модуля `camera-motion` под
//! спрос стадий ([`MotionDemands`]).
//!
//! # Чем это отличается от вида «Совмещение»
//! Вид (`engine::alignment`) считает только пока показан, всегда с картинкой и строит CPU-плоскости для показа.
//! Стадиям ответ нужен на КАЖДЫЙ обработанный кадр (и на кадрах разбега), только тот, что просили, и без картинки
//! вида. Общие куски — геометрия серии (`SeriesMotion`), пирамида яркости и чтение гироскопа (`tracker::luma_pyramid`,
//! `tracker::read_gyro`) — взяты оттуда, своей проводки оценщика здесь нет.
//!
//! # Правило памяти
//! Подача помнит прошлый обработанный кадр (время и, если считали ответ с картинкой, пирамиду). Ответ есть, только
//! если прошлый — ровно предыдущий записанный (`index − 1`, в том числе через названный пропуск записи: DN29, дыру
//! переносит сам модуль по гироскопу). После перемотки прошлого нет: память стадий и так начинается заново.

use camera_motion::image_align::LumaPyramid;
use camera_motion::{FrameStamp, ImagePair, MotionAnswer};
use lab_stages::{MotionDemands, MotionReply, StageMotion};

use crate::engine::alignment::setup::SeriesMotion;
use crate::engine::alignment::side_reader::SideReader;
use crate::engine::alignment::tracker::{CurrentFrame, luma_pyramid, read_gyro};
use crate::engine::alignment_api::AlignmentUnavailable;

/// Ответ подачи на один вопрос (владеет данными; стадии получают его взаймы как [`MotionReply`]).
#[derive(Debug, Clone, PartialEq)]
pub enum OwnedMotionReply {
    /// Не просили.
    NotRequested,
    /// Модуль ответил.
    Answered(MotionAnswer),
    /// Модуль спросить нельзя; слова причины.
    Unavailable(String),
}

impl OwnedMotionReply {
    /// Взаймы для фактов стадии.
    pub fn borrowed(&self) -> MotionReply<'_> {
        match self {
            Self::NotRequested => MotionReply::NotRequested,
            Self::Answered(answer) => MotionReply::Answered(answer),
            Self::Unavailable(reason) => MotionReply::Unavailable(reason),
        }
    }
}

/// Ответы на кадр.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameMotionAnswers {
    /// Только по гироскопу.
    pub gyro: OwnedMotionReply,
    /// Гироскоп + картинка.
    pub gyro_and_image: OwnedMotionReply,
}

impl FrameMotionAnswers {
    /// Ничего не просили.
    pub const NOT_REQUESTED: Self = Self {
        gyro: OwnedMotionReply::NotRequested,
        gyro_and_image: OwnedMotionReply::NotRequested,
    };

    /// Одна причина на все запрошенные ответы.
    fn unavailable(demands: MotionDemands, reason: &str) -> Self {
        let reply = |wanted: bool| {
            if wanted {
                OwnedMotionReply::Unavailable(reason.to_owned())
            } else {
                OwnedMotionReply::NotRequested
            }
        };
        Self {
            gyro: reply(demands.gyro),
            gyro_and_image: reply(demands.gyro_and_image),
        }
    }

    /// Взаймы для фактов стадии.
    pub fn borrowed(&self) -> StageMotion<'_> {
        StageMotion {
            gyro: self.gyro.borrowed(),
            gyro_and_image: self.gyro_and_image.borrowed(),
        }
    }
}

/// Прошлый обработанный кадр.
struct KeptFrame {
    index: u64,
    stamp: FrameStamp,
    /// Пирамида яркости (только если в том кадре просили ответ с картинкой).
    pyramid: Option<LumaPyramid>,
}

/// Подача движения стадиям одной серии (см. модуль).
pub struct StageMotionFeed {
    motion: Result<SeriesMotion, AlignmentUnavailable>,
    side_reader: SideReader,
    previous: Option<KeptFrame>,
    /// Ответы последнего кадра (только в тестах: распределение ожидаемой ошибки на настоящих сериях).
    #[cfg(test)]
    last_answers: Option<FrameMotionAnswers>,
}

impl StageMotionFeed {
    /// Подача для серии: геометрия камеры (или причина, почему её нет) и свой боковой читатель гироскопа.
    pub fn new(motion: Result<SeriesMotion, AlignmentUnavailable>, side_reader: SideReader) -> Self {
        Self {
            motion,
            side_reader,
            previous: None,
            #[cfg(test)]
            last_answers: None,
        }
    }

    /// Ответы на кадр под спрос. Без спроса считается только время кадра (чтобы следующий кадр, если стадия
    /// попросит движение, нашёл прошлый).
    pub fn answers(&mut self, frame: &CurrentFrame<'_>, demands: MotionDemands) -> FrameMotionAnswers {
        let previous = self.previous.take();
        // Ранний выход ниже (нет геометрии/времени) не должен оставить тестам ответ прошлого кадра.
        #[cfg(test)]
        {
            self.last_answers = None;
        }
        let motion = match &self.motion {
            Ok(motion) => motion,
            Err(unavailable) => return FrameMotionAnswers::unavailable(demands, &unavailable.describe()),
        };
        let stamp = match motion.stamp_of(frame.passport) {
            Ok(stamp) => stamp,
            Err(unavailable) => return FrameMotionAnswers::unavailable(demands, &unavailable.describe()),
        };
        // Пирамида — только под ответ с картинкой (распаковка и пирамида 12 Мп — заметное время CPU).
        let pyramid = demands
            .gyro_and_image
            .then(|| luma_pyramid(motion, frame.passport, frame.region));
        let (pyramid, pyramid_problem) = match pyramid {
            Some(Ok(pyramid)) => (Some(pyramid), None),
            Some(Err(unavailable)) => (None, Some(unavailable.describe())),
            None => (None, None),
        };
        let previous = previous.filter(|kept| Some(kept.index) == frame.index.checked_sub(1));
        let answers = match previous {
            _ if !demands.any() => FrameMotionAnswers::NOT_REQUESTED,
            None => FrameMotionAnswers::unavailable(
                demands,
                "прошлый кадр не обработан (первый кадр, перемотка или стадия только что включена)",
            ),
            Some(kept) => {
                let (samples, gyro_problem) = read_gyro(&mut self.side_reader, motion, &kept.stamp, &stamp);
                let gyro_problem = gyro_problem.map(|problem| format!("гироскоп серии не прочитан: {problem}"));
                let ask = |images: Option<ImagePair<'_>>| -> OwnedMotionReply {
                    match &gyro_problem {
                        Some(problem) => OwnedMotionReply::Unavailable(problem.clone()),
                        None => OwnedMotionReply::Answered(motion.estimator().between(
                            &kept.stamp,
                            &stamp,
                            &samples,
                            images,
                        )),
                    }
                };
                let gyro = if demands.gyro {
                    ask(None)
                } else {
                    OwnedMotionReply::NotRequested
                };
                let gyro_and_image = if !demands.gyro_and_image {
                    OwnedMotionReply::NotRequested
                } else if let Some(problem) = &pyramid_problem {
                    OwnedMotionReply::Unavailable(problem.clone())
                } else {
                    match (&kept.pyramid, &pyramid) {
                        (Some(reference), Some(target)) => ask(Some(ImagePair { reference, target })),
                        _ => OwnedMotionReply::Unavailable(
                            "у прошлого кадра нет пирамиды яркости (совмещение по картинке только что включено)"
                                .to_owned(),
                        ),
                    }
                };
                FrameMotionAnswers { gyro, gyro_and_image }
            }
        };
        self.previous = Some(KeptFrame {
            index: frame.index,
            stamp,
            pyramid,
        });
        #[cfg(test)]
        {
            self.last_answers = Some(answers.clone());
        }
        answers
    }

    /// Номер кадра, который подача помнит как прошлый (тесты правила памяти).
    #[cfg(test)]
    pub fn remembered_frame(&self) -> Option<u64> {
        self.previous.as_ref().map(|kept| kept.index)
    }

    /// Ответы, выданные на последний кадр, который дошёл до спроса (тесты на настоящих сериях: какой ответ получила
    /// стадия, включая сложенные кадры, у исхода которых ошибки нет).
    #[cfg(test)]
    pub fn last_answers(&self) -> Option<&FrameMotionAnswers> {
        self.last_answers.as_ref()
    }
}
