//! Факты кадра стенда ([`StageFrameFacts`]) → факты временного слоя (`denoise_vulkan::TemporalFrameFacts`). Чистые
//! функции без GPU: их проверяют тесты модуля.
//!
//! # Пробелы фактов
//! Учёт памяти (`MemoryLedger`) различает «нет модели шума» и «модуль движения не ответил» только по причинам самих
//! источников (`NoModelReason`, `NoMotionReason`). Стенд же может не суметь даже спросить источник: таблица шума не
//! загрузилась, у кадра нет ISO, у серии нет профиля движения, прошлого кадра нет. Таких причин у учёта нет (это
//! открытый пункт сессии). Подменять их чужой причиной («камеры нет в таблице») нельзя, поэтому пробел — отдельный
//! исход [`FactsGap`]: обёртка просит учёт начать память заново явным сбросом, а в окне показывает слова пробела.
//! Значения шума и совмещения при пробеле — «нет данных» (`Unavailable`): даже если учёт когда-нибудь их прочитает,
//! он начнёт память заново, а не сложит кадр.

use camera_motion::{GyroUnavailable, ImageVerdict, NoMotionReason};
use denoise_model::{FrameAlignment, FrameExposure, MemoryForm, NoiseThresholds};
use denoise_vulkan::{AlignmentReference, TemporalFrameFacts};
use noise_model::NoModelReason;

use super::common_knobs::AlignmentChoice;
use crate::facts::{MotionReply, StageFrameFacts, StageNoise};

/// Чего стенд не смог подать временному слою (слова — для окна).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactsGap {
    /// Источник модели шума не спрошен.
    NoiseSourceUnavailable(String),
    /// Модуль движения не спрошен.
    MotionNotAsked(String),
}

impl FactsGap {
    /// Причина словами (для исхода кадра в окне).
    pub fn describe(&self) -> String {
        match self {
            Self::NoiseSourceUnavailable(reason) => format!("нет модели шума — {reason}"),
            Self::MotionNotAsked(reason) => format!("движение камеры не известно — {reason}"),
        }
    }
}

/// Факты кадра временного слоя и пробел, если он есть.
#[derive(Debug, Clone, PartialEq)]
pub struct MappedFacts {
    /// Факты для `TemporalDenoiser::prepare_frame`.
    pub facts: TemporalFrameFacts,
    /// Пробел (первый по порядку: шум, потом движение); `Some` — кадр обязан начать память заново.
    pub gap: Option<FactsGap>,
}

/// «Нет данных» шума на месте пробела (см. модуль): учёт с ним не складывает.
const NOISE_PLACEHOLDER: NoiseThresholds = NoiseThresholds::Unavailable(NoModelReason::ProfileAbsent);

/// «Нет данных» движения на месте пробела: ни гироскопа, ни картинки модулю не дали — так и есть.
fn motion_placeholder() -> FrameAlignment {
    FrameAlignment::Unavailable(placeholder_reason())
}

/// Переводит факты кадра стенда в факты временного слоя по правилу совмещения и форме памяти стадии.
pub fn map_frame_facts(
    facts: &StageFrameFacts<'_>,
    alignment: AlignmentChoice,
    memory_form: MemoryForm,
) -> MappedFacts {
    let (noise, noise_gap) = match facts.noise {
        StageNoise::Resolved(outcome) => (NoiseThresholds::from_outcome(outcome), None),
        StageNoise::SourceUnavailable(reason) => (
            NOISE_PLACEHOLDER,
            Some(FactsGap::NoiseSourceUnavailable(reason.to_owned())),
        ),
    };
    let (alignment, motion_gap) = frame_alignment(facts, alignment, memory_form);
    let alignment_reference = match memory_form {
        MemoryForm::Anchored => AlignmentReference::AnchorFrame,
        MemoryForm::FrameFollowing => AlignmentReference::PreviousFrame,
    };
    let exposure = match (facts.exposure.exposure_time, facts.exposure.iso) {
        (Some(exposure_time), Some(iso)) => FrameExposure::from_result(exposure_time, iso),
        // Нет поля — экспозиция не сообщена (учёт назовёт это своей причиной `ExposureUnreported`).
        _ => FrameExposure::Unreported,
    };
    MappedFacts {
        facts: TemporalFrameFacts {
            stream: facts.stream.clone(),
            sequence: facts.sequence,
            noise,
            alignment,
            alignment_reference,
            exposure,
        },
        gap: noise_gap.or(motion_gap),
    }
}

/// Совмещение по правилу стадии: «штатив» — явное допущение, модуль движения — его ответ в координатах плоскости.
fn frame_alignment(
    facts: &StageFrameFacts<'_>,
    choice: AlignmentChoice,
    memory_form: MemoryForm,
) -> (FrameAlignment, Option<FactsGap>) {
    let reply = facts.motion.for_demand(choice.motion_demand_for(memory_form));
    let mut gap = None;
    let alignment = FrameAlignment::resolve(choice.policy(), facts.plane_origin, || match reply {
        MotionReply::Answered(answer) => answer.clone(),
        MotionReply::Unavailable(reason) => {
            gap = Some(FactsGap::MotionNotAsked(reason.to_owned()));
            camera_motion::MotionAnswer::Unavailable(placeholder_reason())
        }
        MotionReply::NotRequested => {
            gap = Some(FactsGap::MotionNotAsked(
                "владелец цепочки не посчитал ответ, который просила стадия".to_owned(),
            ));
            camera_motion::MotionAnswer::Unavailable(placeholder_reason())
        }
    });
    match gap {
        // При пробеле — «нет данных», а не то, что собрал `resolve` из заглушки (они совпадают; так явнее).
        Some(gap) => (motion_placeholder(), Some(gap)),
        None => (alignment, None),
    }
}

/// Причина «нет данных» для заглушки: модулю не дали ни гироскопа, ни картинки.
fn placeholder_reason() -> NoMotionReason {
    NoMotionReason::NoEvidence {
        gyro: GyroUnavailable::NoSamples,
        image: ImageVerdict::NotProvided,
    }
}

#[cfg(test)]
#[path = "facts_mapping_tests.rs"]
mod tests;
