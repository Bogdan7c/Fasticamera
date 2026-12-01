//! Ручки, общие у обоих кандидатов временного слоя: предел накопления, способ выборки истории, правило совмещения,
//! допуск совмещения.
//!
//! Предел и выборка — общие параметры рамки сложения (`denoise_model::TemporalParams`), совмещение — правило сборки
//! фактов кадра (`denoise_model::AlignmentUse` и какой ответ модуля движения брать). Своих диапазонов у предела в
//! `denoise-model` нет (там только «не меньше 1 кадра»), поэтому диапазон ручки — решение стенда. Допуск совмещения —
//! тоже общий параметр рамки (`denoise_model::AlignmentTolerance`, по нему учёт памяти решает «складывать или начать
//! заново»); модель требует только «больше 0», диапазон ручки 0.1–4 px — решение стенда, умолчание — умолчание модели.

use denoise_model::{
    AccumulationLimit, AlignmentTolerance, AlignmentUse, HistorySampler, MemoryForm, SaturationLevel, TemporalParams,
};

use crate::choice::{ChoiceId, ChoiceKnobSpec, ChoiceOption};
use crate::facts::MotionDemand;
use crate::knob::{KnobId, KnobScale, KnobSpec, KnobUnit};
use crate::stage::StageKnobs;

/// Ручка «Предел накопления».
pub const ACCUMULATION_LIMIT: KnobSpec = KnobSpec {
    id: KnobId("accumulation_limit"),
    title: "Предел накопления",
    hint: "Сколько кадров память может сложить в одной точке. Больше — чище (шум падает примерно как корень из \
           числа кадров: 16 кадров — вчетверо), но память дольше помнит старое: хвосты за движущимся тянутся \
           дольше. 1 — память не копится, картинка как без слоя.",
    unit: KnobUnit::Frames,
    min: 1.0,
    max: 64.0,
    default: 16.0,
    scale: KnobScale::Logarithmic,
};

/// Возможность выборки «Ближайший».
pub const SAMPLER_NEAREST: ChoiceId = ChoiceId("nearest");
/// Возможность выборки «Билинейная».
pub const SAMPLER_BILINEAR: ChoiceId = ChoiceId("bilinear");
/// Возможность выборки «Catmull–Rom».
pub const SAMPLER_CATMULL_ROM: ChoiceId = ChoiceId("catmull_rom");

/// Ручка «Выборка истории».
pub const SAMPLER: ChoiceKnobSpec = ChoiceKnobSpec {
    id: KnobId("sampler"),
    title: "Выборка истории",
    hint: "Как читать память, когда камера сдвинулась на долю пикселя. Каждый кадр память читается со сдвигом и \
           пишется снова, поэтому мягкая выборка за десятки кадров мылит мелкую фактуру.",
    options: &[
        ChoiceOption {
            id: SAMPLER_NEAREST,
            title: "Ближайший отсчёт",
            hint: "Без размытия, но со ступенькой до пикселя. Самый дешёвый.",
        },
        ChoiceOption {
            id: SAMPLER_BILINEAR,
            title: "Билинейная",
            hint: "Гладко, но за десятки кадров заметно мылит мелкую фактуру.",
        },
        ChoiceOption {
            id: SAMPLER_CATMULL_ROM,
            title: "Catmull–Rom",
            hint: "Мылит много меньше билинейной; на резких краях может слегка «перелетать».",
        },
    ],
    default: SAMPLER_CATMULL_ROM,
};

/// Возможность совмещения «штатив».
pub const ALIGNMENT_TRIPOD: ChoiceId = ChoiceId("tripod");
/// Возможность совмещения «модуль движения: гироскоп».
pub const ALIGNMENT_GYRO: ChoiceId = ChoiceId("gyro");
/// Возможность совмещения «гироскоп + картинка».
pub const ALIGNMENT_GYRO_AND_IMAGE: ChoiceId = ChoiceId("gyro_and_image");

/// Ручка «Совмещение кадров».
pub const ALIGNMENT: ChoiceKnobSpec = ChoiceKnobSpec {
    id: KnobId("alignment"),
    title: "Совмещение кадров",
    hint: "Откуда слой знает, как прошлый кадр лёг на этот. Если модуль движения не ответил, память в этом кадре \
           начинается заново (причина видна в цифрах), а не складывается вслепую.",
    options: &[
        ChoiceOption {
            id: ALIGNMENT_TRIPOD,
            title: "Без совмещения (штатив)",
            hint: "Считать, что камера не двигалась. Только для серий со штатива: с рук даст призраки.",
        },
        ChoiceOption {
            id: ALIGNMENT_GYRO,
            title: "Модуль движения: гироскоп",
            hint: "Поворот камеры по гироскопу. Быстро; сдвиг стабилизатора линзы гироскоп не видит, поэтому его \
                   ошибка — пиксели: при «Допуске совмещения» по умолчанию кадры не складываются с памятью.",
        },
        ChoiceOption {
            id: ALIGNMENT_GYRO_AND_IMAGE,
            title: "Гироскоп + картинка",
            hint: "Гироскоп, уточнённый по самой картинке (как в виде «Совмещение»). Точнее, но на стенде считается \
                   на процессоре — проигрывание медленнее.",
        },
    ],
    default: ALIGNMENT_GYRO_AND_IMAGE,
};

/// Возможность формы памяти «Опорная память (05c)».
pub const MEMORY_FORM_ANCHORED: ChoiceId = ChoiceId("anchored");
/// Возможность формы памяти «За кадром (сессия 05)».
pub const MEMORY_FORM_FRAME_FOLLOWING: ChoiceId = ChoiceId("frame_following");

/// Ручка «Форма памяти» (только для кандидата 1: сравнение новой опорной памяти с прежней).
pub const MEMORY_FORM: ChoiceKnobSpec = ChoiceKnobSpec {
    id: KnobId("memory_form"),
    title: "Форма памяти",
    hint: "Как хранится память прошлых кадров. «Опорная» держит целую сетку якоря без повторной \
           передискретизации, с прямым совмещением к якорю и 3×3-проверкой движения. «За кадром» — \
           прежняя форма сессии 05 (для сравнения A/B).",
    options: &[
        ChoiceOption {
            id: MEMORY_FORM_ANCHORED,
            title: "Опорная (без мыла, 05c)",
            hint: "Память в координатах якоря, 5-точечный Catmull–Rom через TMU, 3×3-отсечение движения.",
        },
        ChoiceOption {
            id: MEMORY_FORM_FRAME_FOLLOWING,
            title: "За кадром (сессия 05)",
            hint: "Прежняя рекурсивная форма памяти (для наглядного сравнения).",
        },
    ],
    default: MEMORY_FORM_ANCHORED,
};

/// Форма памяти по имени возможности (`None` — неизвестное имя).
pub fn memory_form_from_choice(option: ChoiceId) -> Option<MemoryForm> {
    match option {
        MEMORY_FORM_ANCHORED => Some(MemoryForm::Anchored),
        MEMORY_FORM_FRAME_FOLLOWING => Some(MemoryForm::FrameFollowing),
        _ => None,
    }
}

/// Форма памяти из набора ручек стадии (`FrameFollowing`, если стадия не объявляет ручку `MEMORY_FORM`,
/// например кандидат 2).
pub fn memory_form_from_knobs(knobs: &StageKnobs) -> Result<MemoryForm, String> {
    match knobs.choice(MEMORY_FORM.id) {
        None => Ok(MemoryForm::FrameFollowing),
        Some(option) => memory_form_from_choice(option)
            .ok_or_else(|| format!("ручка `{}`: неизвестная форма памяти `{option}`", MEMORY_FORM.id)),
    }
}

/// Ручка «Допуск совмещения» (пиксели кадра — отсчёты сенсора; ошибку модуль движения называет у оптической оси).
pub const ALIGNMENT_TOLERANCE: KnobSpec = KnobSpec {
    id: KnobId("alignment_tolerance"),
    title: "Допуск совмещения",
    hint: "Если модуль движения не уверен в совмещении сильнее этого, кадр не складывается с памятью — меньше \
           двоений, больше шума на движении. Совмещение по картинке обычно уверено до четверти пикселя, по одному \
           гироскопу на основной камере (со стабилизатором линзы) — ошибается на пиксели.",
    unit: KnobUnit::Pixels,
    min: 0.1,
    max: 4.0,
    default: AlignmentTolerance::DEFAULT.pixels(),
    scale: KnobScale::Logarithmic,
};

/// Правило совмещения стадии (что значит выбор ручки [`ALIGNMENT`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignmentChoice {
    /// Явное допущение неподвижности.
    Tripod,
    /// Ответ модуля движения по гироскопу.
    Gyro,
    /// Ответ модуля движения по гироскопу с уточнением по картинке.
    GyroAndImage,
}

impl AlignmentChoice {
    /// Выбор по имени возможности (`None` — у ручки такой нет).
    pub fn from_choice(option: ChoiceId) -> Option<Self> {
        match option {
            ALIGNMENT_TRIPOD => Some(Self::Tripod),
            ALIGNMENT_GYRO => Some(Self::Gyro),
            ALIGNMENT_GYRO_AND_IMAGE => Some(Self::GyroAndImage),
            _ => None,
        }
    }

    /// Правило совмещения учёта.
    pub fn policy(self) -> AlignmentUse {
        match self {
            Self::Tripod => AlignmentUse::AssumeStatic,
            Self::Gyro | Self::GyroAndImage => AlignmentUse::MotionModule,
        }
    }

    /// Какой ответ модуля движения нужен (для прежней формы `FrameFollowing`).
    pub fn motion_demand(self) -> MotionDemand {
        self.motion_demand_for(MemoryForm::FrameFollowing)
    }

    /// Какой ответ модуля движения нужен с учётом формы памяти (`Anchored` просит прямой перенос к якорю).
    pub fn motion_demand_for(self, memory_form: MemoryForm) -> MotionDemand {
        match (self, memory_form) {
            (Self::Tripod, _) => MotionDemand::None,
            (Self::Gyro, MemoryForm::FrameFollowing) => MotionDemand::Gyro,
            (Self::GyroAndImage, MemoryForm::FrameFollowing) => MotionDemand::GyroAndImage,
            (Self::Gyro, MemoryForm::Anchored) => MotionDemand::AnchorGyro,
            (Self::GyroAndImage, MemoryForm::Anchored) => MotionDemand::AnchorGyroAndImage,
        }
    }
}

/// Выборка по имени возможности (`None` — у ручки такой нет).
pub fn sampler_from_choice(option: ChoiceId) -> Option<HistorySampler> {
    match option {
        SAMPLER_NEAREST => Some(HistorySampler::Nearest),
        SAMPLER_BILINEAR => Some(HistorySampler::Bilinear),
        SAMPLER_CATMULL_ROM => Some(HistorySampler::CatmullRom),
        _ => None,
    }
}

/// Общие ручки, переведённые в типы `denoise-model`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CommonTemporalKnobs {
    /// Параметры рамки сложения.
    pub params: TemporalParams,
    /// Правило совмещения.
    pub alignment: AlignmentChoice,
}

/// Общие ручки стадии → параметры рамки и правило совмещения. Ошибка — словами, с именем ручки (значения уже
/// проверены набором по описанию, так что ошибка здесь — расхождение описания стенда с моделью, дефект).
pub fn common_knobs(knobs: &StageKnobs) -> Result<CommonTemporalKnobs, String> {
    let limit_frames = knobs
        .value(ACCUMULATION_LIMIT.id)
        .ok_or_else(|| missing(ACCUMULATION_LIMIT.id))?
        .get();
    // f64 → f32: предел — целые кадры до 64, точность f32 с запасом.
    let limit = AccumulationLimit::new(limit_frames as f32)
        .map_err(|error| format!("ручка `{}`: {error}", ACCUMULATION_LIMIT.id))?;
    let sampler_option = knobs.choice(SAMPLER.id).ok_or_else(|| missing(SAMPLER.id))?;
    let sampler = sampler_from_choice(sampler_option)
        .ok_or_else(|| format!("ручка `{}`: неизвестная выборка `{sampler_option}`", SAMPLER.id))?;
    let tolerance_pixels = knobs
        .value(ALIGNMENT_TOLERANCE.id)
        .ok_or_else(|| missing(ALIGNMENT_TOLERANCE.id))?
        .get();
    let alignment_tolerance = AlignmentTolerance::new(tolerance_pixels)
        .map_err(|error| format!("ручка `{}`: {error}", ALIGNMENT_TOLERANCE.id))?;
    let alignment_option = knobs.choice(ALIGNMENT.id).ok_or_else(|| missing(ALIGNMENT.id))?;
    let alignment = AlignmentChoice::from_choice(alignment_option)
        .ok_or_else(|| format!("ручка `{}`: неизвестное совмещение `{alignment_option}`", ALIGNMENT.id))?;
    Ok(CommonTemporalKnobs {
        params: TemporalParams {
            limit,
            sampler,
            // Порог насыщения — свойство сенсора, а не вкуса: ручки у него нет (умолчание модели).
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance,
        },
        alignment,
    })
}

/// Ручки нет в значениях стадии (дефект: значения строятся по описанию стадии).
pub(super) fn missing(knob: KnobId) -> String {
    format!("ручки `{knob}` нет в значениях стадии")
}
