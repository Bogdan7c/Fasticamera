//! Движение камеры для стадий стенда:
//! * попарный ответ `t−1 → t` (`gyro`, `gyro_and_image`) для прежней формы `FrameFollowing`;
//! * прямой ответ `anchor → t` (`anchor_gyro`, `anchor_gyro_and_image`) для опорной памяти `Anchored`,
//!   убирающий накопленный дрейф 2–3,8 px за 16 кадров (замер 05c: прямой LK L1 даёт 0,10 px).
//!
//! # Прямое совмещение с опорным ключевым кадром (`keyframe`)
//! * На кадре начала памяти (первый кадр, перемотка или после [`StageMotionFeed::note_anchor_restarted`])
//!   ключевой кадр равен кадру-якорю (`keyframe_to_anchor = I`).
//! * Каждый следующий кадр совмещается НАПРЯМУЮ с ключевым кадром через `MotionEstimator::between`.
//!   Итог относительно исходного якоря — композиция `keyframe_to_anchor · target_to_keyframe`.
//! * Если на длинной панораме сдвиг от ключевого кадра превысил `KEYFRAME_PROMOTE_SHIFT_PX` (128 px)
//!   или прошло `KEYFRAME_PROMOTE_FRAMES` (60 кадров ≈ 2 с), текущий кадр становится новым ключевым
//!   кадром с накопленной гомографией `keyframe_to_anchor` — панорама любой длины идёт без сбросов
//!   памяти и без роста времени чтения гироскопа.

use camera_motion::image_align::LumaPyramid;
use camera_motion::{FrameMotion, FrameStamp, ImagePair, MotionAnswer, OpticalStabilization, TargetToReference};
use lab_stages::{MotionDemands, MotionReply, StageMotion};

use crate::engine::alignment::setup::SeriesMotion;
use crate::engine::alignment::side_reader::SideReader;
use crate::engine::alignment::tracker::{CurrentFrame, luma_pyramid, read_gyro};
use crate::engine::alignment_api::AlignmentUnavailable;

/// Порог сдвига центра кадра от ключевого (половина `max_center_shift_px = 256`), при котором
/// ключевой кадр переносится вперёд без сброса опорной памяти.
const KEYFRAME_PROMOTE_SHIFT_PX: f64 = 128.0;
/// Наибольший интервал кадров до переноса ключевого кадра (ограничивает окно чтения гироскопа ~2 с).
const KEYFRAME_PROMOTE_FRAMES: u64 = 60;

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

/// Ответы на кадр (попарные и прямые к якорю).
#[derive(Debug, Clone, PartialEq)]
pub struct FrameMotionAnswers {
    /// Попарно (`t−1 → t`), только по гироскопу.
    pub gyro: OwnedMotionReply,
    /// Попарно (`t−1 → t`), гироскоп + картинка.
    pub gyro_and_image: OwnedMotionReply,
    /// Напрямую к якорю (`anchor → t`), только по гироскопу.
    pub anchor_gyro: OwnedMotionReply,
    /// Напрямую к якорю (`anchor → t`), гироскоп + картинка.
    pub anchor_gyro_and_image: OwnedMotionReply,
}

impl FrameMotionAnswers {
    /// Ничего не просили.
    pub const NOT_REQUESTED: Self = Self {
        gyro: OwnedMotionReply::NotRequested,
        gyro_and_image: OwnedMotionReply::NotRequested,
        anchor_gyro: OwnedMotionReply::NotRequested,
        anchor_gyro_and_image: OwnedMotionReply::NotRequested,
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
            anchor_gyro: reply(demands.anchor_gyro),
            anchor_gyro_and_image: reply(demands.anchor_gyro_and_image),
        }
    }

    /// Взаймы для фактов стадии.
    pub fn borrowed(&self) -> StageMotion<'_> {
        StageMotion {
            gyro: self.gyro.borrowed(),
            gyro_and_image: self.gyro_and_image.borrowed(),
            anchor_gyro: self.anchor_gyro.borrowed(),
            anchor_gyro_and_image: self.anchor_gyro_and_image.borrowed(),
        }
    }
}

/// Запомненный кадр (прошлый или ключевой кадр якоря).
#[derive(Clone)]
struct KeptFrame {
    index: u64,
    stamp: FrameStamp,
    pyramid: Option<LumaPyramid>,
}

/// Ключевой кадр для прямого совмещения с якорем.
struct AnchorKeyframe {
    frame: KeptFrame,
    /// Гомография «ключевой кадр → исходный кадр-якорь текущей памяти».
    keyframe_to_anchor: TargetToReference,
    /// Подтверждённая гомография последнего успешного кадра относительно ключевого (`t−1 → keyframe`):
    /// служит точным начальным приближением для следующего кадра без накопления ошибки гироскопа на OIS.
    last_to_keyframe: TargetToReference,
}

/// Подача движения стадиям одной серии (см. модуль).
pub struct StageMotionFeed {
    motion: Result<SeriesMotion, AlignmentUnavailable>,
    side_reader: SideReader,
    previous: Option<KeptFrame>,
    anchor: Option<AnchorKeyframe>,
    /// Ответы последнего кадра (только в тестах).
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
            anchor: None,
            #[cfg(test)]
            last_answers: None,
        }
    }

    /// Стадия опорной памяти начала память заново на только что обработанном кадре: делаем этот
    /// кадр новым якорем (ключевым кадром с тождественной гомографией).
    pub fn note_anchor_restarted(&mut self) {
        self.anchor = self.previous.clone().map(|frame| AnchorKeyframe {
            frame,
            keyframe_to_anchor: TargetToReference::IDENTITY,
            last_to_keyframe: TargetToReference::IDENTITY,
        });
    }

    /// Ответы на кадр под спрос.
    pub fn answers(&mut self, frame: &CurrentFrame<'_>, demands: MotionDemands) -> FrameMotionAnswers {
        let previous = self.previous.take();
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
        let wants_pyramid = demands.gyro_and_image || demands.anchor_gyro_and_image;
        let pyramid = wants_pyramid.then(|| luma_pyramid(motion, frame.passport, frame.region));
        let (pyramid, pyramid_problem) = match pyramid {
            Some(Ok(pyramid)) => (Some(pyramid), None),
            Some(Err(unavailable)) => (None, Some(unavailable.describe())),
            None => (None, None),
        };
        let is_contiguous = previous
            .as_ref()
            .is_some_and(|kept| Some(kept.index) == frame.index.checked_sub(1));
        let previous = previous.filter(|_| is_contiguous);
        if !is_contiguous {
            // Перемотка или первый кадр: прежний якорь больше не относится к этому месту серии.
            self.anchor = None;
        }

        let answers = match previous {
            _ if !demands.any() => FrameMotionAnswers::NOT_REQUESTED,
            None => FrameMotionAnswers::unavailable(
                demands,
                "прошлый кадр не обработан (первый кадр, перемотка или стадия только что включена)",
            ),
            Some(kept) => {
                // 1. Попарные ответы (`t−1 → t`), если их просила стадия `FrameFollowing`.
                let (gyro, gyro_and_image) = if demands.gyro || demands.gyro_and_image {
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
                    let g = if demands.gyro {
                        ask(None)
                    } else {
                        OwnedMotionReply::NotRequested
                    };
                    let gi = if !demands.gyro_and_image {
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
                    (g, gi)
                } else {
                    (OwnedMotionReply::NotRequested, OwnedMotionReply::NotRequested)
                };

                // 2. Прямые ответы к кадру-якорю (`anchor → t`) для опорной памяти `Anchored`.
                let (anchor_gyro, anchor_gyro_and_image) = if demands.anchor_gyro || demands.anchor_gyro_and_image {
                    // Если якорь ещё не задан (первый шаг после запуска/перемотки), якорем служит `kept`.
                    let anchor_kf = self.anchor.get_or_insert_with(|| AnchorKeyframe {
                        frame: kept.clone(),
                        keyframe_to_anchor: TargetToReference::IDENTITY,
                        last_to_keyframe: TargetToReference::IDENTITY,
                    });
                    let kf_stamp = anchor_kf.frame.stamp.clone();
                    let kf_index = anchor_kf.frame.index;
                    let kf_to_anchor = anchor_kf.keyframe_to_anchor;
                    let prev_to_kf = anchor_kf.last_to_keyframe;

                    let wrap_anchor_answer = |raw_answer: MotionAnswer| -> (
                        OwnedMotionReply,
                        Option<TargetToReference>,
                        Option<TargetToReference>,
                    ) {
                        match raw_answer {
                            MotionAnswer::Ready(fm) => {
                                let composed = compose_target_to_reference(&kf_to_anchor, &fm.transform);
                                let raw_shift = center_shift_px(motion, &fm.transform);
                                let promote = raw_shift > KEYFRAME_PROMOTE_SHIFT_PX
                                    || frame.index.saturating_sub(kf_index) >= KEYFRAME_PROMOTE_FRAMES;
                                let composed_answer = MotionAnswer::Ready(FrameMotion {
                                    transform: composed,
                                    ..fm
                                });
                                (
                                    OwnedMotionReply::Answered(composed_answer),
                                    Some(fm.transform),
                                    promote.then_some(composed),
                                )
                            }
                            other => (OwnedMotionReply::Answered(other), None, None),
                        }
                    };

                    let (ag, ag_to_kf, ag_promote) = if demands.anchor_gyro {
                        let (samples, gyro_problem) = read_gyro(&mut self.side_reader, motion, &kf_stamp, &stamp);
                        match gyro_problem {
                            Some(problem) => (
                                OwnedMotionReply::Unavailable(format!("гироскоп серии не прочитан: {problem}")),
                                None,
                                None,
                            ),
                            None => wrap_anchor_answer(motion.estimator().between(&kf_stamp, &stamp, &samples, None)),
                        }
                    } else {
                        (OwnedMotionReply::NotRequested, None, None)
                    };

                    let (agi, agi_to_kf, agi_promote) = if !demands.anchor_gyro_and_image {
                        (OwnedMotionReply::NotRequested, None, None)
                    } else if let Some(problem) = &pyramid_problem {
                        (OwnedMotionReply::Unavailable(problem.clone()), None, None)
                    } else {
                        match (&anchor_kf.frame.pyramid, &pyramid) {
                            (Some(reference), Some(target)) => {
                                // На OIS-камерах (cam2) линза гасит дрожание руки, поэтому многокадровый
                                // гироскоп уходит на 20–40 px мимо картинки. Начальное приближение от
                                // предыдущего кадра (`prev_to_kf`, а без OIS — с 1-кадровым шагом гироскопа)
                                // всегда лежит в пределах ~1 px от истинного сдвига.
                                let seed = match motion.estimator().geometry().stabilization() {
                                    OpticalStabilization::ActiveUnreported => prev_to_kf,
                                    OpticalStabilization::Absent => {
                                        let (step_samples, step_err) =
                                            read_gyro(&mut self.side_reader, motion, &kept.stamp, &stamp);
                                        if step_err.is_none()
                                            && let MotionAnswer::Ready(step) =
                                                motion.estimator().between(&kept.stamp, &stamp, &step_samples, None)
                                        {
                                            compose_target_to_reference(&prev_to_kf, &step.transform)
                                        } else {
                                            prev_to_kf
                                        }
                                    }
                                };
                                wrap_anchor_answer(motion.estimator().align_to_reference_with_seed(
                                    &kf_stamp,
                                    &stamp,
                                    &seed,
                                    ImagePair { reference, target },
                                ))
                            }
                            _ => (
                                OwnedMotionReply::Unavailable(
                                    "у кадра-якоря нет пирамиды яркости (совмещение по картинке только что включено)"
                                        .to_owned(),
                                ),
                                None,
                                None,
                            ),
                        }
                    };
                    if let Some(new_kf_to_anchor) = agi_promote.or(ag_promote) {
                        self.anchor = Some(AnchorKeyframe {
                            frame: KeptFrame {
                                index: frame.index,
                                stamp: stamp.clone(),
                                pyramid: pyramid.clone(),
                            },
                            keyframe_to_anchor: new_kf_to_anchor,
                            last_to_keyframe: TargetToReference::IDENTITY,
                        });
                    } else if let (Some(anchor_kf), Some(latest)) = (self.anchor.as_mut(), agi_to_kf.or(ag_to_kf)) {
                        anchor_kf.last_to_keyframe = latest;
                    }
                    (ag, agi)
                } else {
                    (OwnedMotionReply::NotRequested, OwnedMotionReply::NotRequested)
                };

                FrameMotionAnswers {
                    gyro,
                    gyro_and_image,
                    anchor_gyro,
                    anchor_gyro_and_image,
                }
            }
        };

        let current_kept = KeptFrame {
            index: frame.index,
            stamp,
            pyramid,
        };
        if self.anchor.is_none() && (demands.anchor_gyro || demands.anchor_gyro_and_image) {
            self.anchor = Some(AnchorKeyframe {
                frame: current_kept.clone(),
                keyframe_to_anchor: TargetToReference::IDENTITY,
                last_to_keyframe: TargetToReference::IDENTITY,
            });
        }
        self.previous = Some(current_kept);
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

    /// Ответы, выданные на последний кадр.
    #[cfg(test)]
    pub fn last_answers(&self) -> Option<&FrameMotionAnswers> {
        self.last_answers.as_ref()
    }
}

/// Композиция гомографий буфера: `p_anchor = keyframe_to_anchor · (target_to_keyframe · p_target)`.
fn compose_target_to_reference(outer: &TargetToReference, inner: &TargetToReference) -> TargetToReference {
    let a = outer.matrix;
    let b = inner.matrix;
    let mut out = [[0.0_f64; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    if out[2][2].abs() > 1e-12 {
        let inv = 1.0 / out[2][2];
        for row in &mut out {
            for v in row {
                *v *= inv;
            }
        }
    }
    TargetToReference { matrix: out }
}

/// Сдвиг оптической оси под действием `transform`, пиксели буфера.
fn center_shift_px(motion: &SeriesMotion, transform: &TargetToReference) -> f64 {
    let axis = motion.estimator().geometry().principal_point();
    transform.map(axis).distance_to(axis).pixels()
}
