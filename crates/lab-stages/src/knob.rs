//! Ручка стадии: что она значит, в каких единицах, в каком диапазоне и как её крутить.
//!
//! # Два рода ручек ([`StageKnob`])
//! * **Число** ([`KnobSpec`]): диапазон, единица, шкала ползунка. Значение из набора настроек проходит проверку
//!   по описанию и становится [`KnobValue`]: дальше по коду ходит только проверенное число.
//! * **Выбор** ([`ChoiceKnobSpec`], модуль [`crate::choice`]): одна из названных возможностей (способ выборки
//!   истории, правило совмещения) — то, что числом не выражается. В наборе настроек хранится стабильное имя
//!   возможности ([`ChoiceId`]), а не её номер: перестановка возможностей в описании не ломает сохранённые наборы.
//!
//! Инвариант 4 плана `denoise`: пороги шумодава — множители к модели шума, а не абсолютные числа. Поэтому у
//! ручек есть единица [`KnobUnit::NoiseSigmas`]; абсолютных «кодов RAW» среди единиц нет намеренно.

use std::fmt;

pub use crate::choice::{ChoiceId, ChoiceKnobSpec, ChoiceOption};

/// Имя ручки в наборе настроек: латиница, `snake_case`. Переименование ломает сохранённые наборы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KnobId(pub &'static str);

impl fmt::Display for KnobId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Единица ручки (подпись рядом с числом в окне стенда).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobUnit {
    /// Доля 0…1 (вес смешивания, сила).
    Fraction,
    /// Ступени экспозиции.
    Ev,
    /// Множитель к σ шума из модели шума.
    NoiseSigmas,
    /// Пиксели кадра (радиус, размер окна).
    Pixels,
    /// Безразмерный множитель.
    Multiplier,
    /// Число кадров (предел накопления временного слоя).
    Frames,
    /// Доля белого: линейный сигнал, где 1 — белый сенсора (уровень «где кончаются тени»).
    FractionOfWhite,
}

impl KnobUnit {
    /// Короткая подпись единицы для окна стенда.
    pub fn label(self) -> &'static str {
        match self {
            Self::Fraction => "доля",
            Self::Ev => "EV",
            Self::NoiseSigmas => "σ шума",
            Self::Pixels => "пкс",
            Self::Multiplier => "×",
            Self::Frames => "кадров",
            Self::FractionOfWhite => "доля белого",
        }
    }
}

/// Как ползунок ручки раскладывает диапазон.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobScale {
    /// Равные шаги ползунка — равные шаги числа.
    Linear,
    /// Равные шаги ползунка — равные отношения числа (для множителей; нижняя граница > 0).
    Logarithmic,
}

/// Описание числовой ручки (статические данные стадии).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnobSpec {
    /// Имя в наборе настроек.
    pub id: KnobId,
    /// Подпись в окне (по-русски, решение сессии 02).
    pub title: &'static str,
    /// Подсказка: что делает ручка и куда её крутить.
    pub hint: &'static str,
    /// Единица.
    pub unit: KnobUnit,
    /// Нижняя граница (включительно).
    pub min: f64,
    /// Верхняя граница (включительно).
    pub max: f64,
    /// Значение по умолчанию (внутри диапазона).
    pub default: f64,
    /// Раскладка ползунка.
    pub scale: KnobScale,
}

/// Проверенное значение числовой ручки: конечное и внутри диапазона своего описания.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct KnobValue(f64);

impl KnobValue {
    /// Число.
    pub fn get(self) -> f64 {
        self.0
    }
}

/// Род ручки (для сообщения «в файле не тот род значения»).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobKind {
    /// Числовая ручка.
    Number,
    /// Ручка-выбор.
    Choice,
}

impl fmt::Display for KnobKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Number => "число",
            Self::Choice => "имя возможности (строка)",
        })
    }
}

/// Почему значение не годится ручке.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum KnobValueError {
    /// NaN или бесконечность.
    #[error("значение {value} не конечно")]
    NotFinite {
        /// Что пришло.
        value: f64,
    },
    /// Вне диапазона ручки.
    #[error("значение {value} вне диапазона {min}…{max}")]
    OutOfRange {
        /// Что пришло.
        value: f64,
        /// Нижняя граница.
        min: f64,
        /// Верхняя граница.
        max: f64,
    },
    /// Значение не того рода: число для ручки-выбора или имя возможности для числовой ручки.
    #[error("ручке нужно {expected}, а в наборе {found}")]
    WrongKind {
        /// Что ждёт ручка.
        expected: KnobKind,
        /// Что пришло (как есть, текстом).
        found: String,
    },
    /// У ручки-выбора нет такой возможности.
    #[error("нет возможности `{option}` (есть: {known})")]
    UnknownOption {
        /// Имя из набора.
        option: String,
        /// Имена возможностей ручки через запятую.
        known: String,
    },
}

/// Ошибка в самом описании ручки (дефект стадии, ловится тестом реестра).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("описание ручки `{knob}`: {what}")]
pub struct KnobSpecError {
    /// Ручка.
    pub knob: KnobId,
    /// Что не так.
    pub what: String,
}

/// Имя — латиница `snake_case` (ручки, возможности выбора): так оно стабильно в JSON набора.
pub(crate) fn is_snake_case(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|symbol| symbol.is_ascii_lowercase() || symbol.is_ascii_digit() || symbol == '_')
}

impl KnobSpec {
    /// Проверяет число и превращает его в значение ручки.
    pub fn check(&self, value: f64) -> Result<KnobValue, KnobValueError> {
        if !value.is_finite() {
            return Err(KnobValueError::NotFinite { value });
        }
        if value < self.min || value > self.max {
            return Err(KnobValueError::OutOfRange {
                value,
                min: self.min,
                max: self.max,
            });
        }
        Ok(KnobValue(value))
    }

    /// Значение по умолчанию (описание проверено [`Self::validate`]).
    pub fn default_value(&self) -> KnobValue {
        KnobValue(self.default)
    }

    /// Описание само по себе осмысленно: границы конечны и упорядочены, умолчание внутри, у логарифмической
    /// шкалы нижняя граница больше нуля.
    pub fn validate(&self) -> Result<(), KnobSpecError> {
        let fail = |what: &str| {
            Err(KnobSpecError {
                knob: self.id,
                what: what.to_owned(),
            })
        };
        if !self.min.is_finite() || !self.max.is_finite() || self.min >= self.max {
            return fail("границы должны быть конечны и min < max");
        }
        if self.check(self.default).is_err() {
            return fail("умолчание вне диапазона");
        }
        if self.scale == KnobScale::Logarithmic && self.min <= 0.0 {
            return fail("у логарифмической шкалы нижняя граница должна быть > 0");
        }
        if !is_snake_case(self.id.0) {
            return fail("имя — латиница snake_case");
        }
        Ok(())
    }
}

/// Ручка стадии любого рода (элемент [`crate::StageDescriptor::knobs`], в порядке показа).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StageKnob {
    /// Числовая ручка.
    Number(KnobSpec),
    /// Ручка-выбор.
    Choice(ChoiceKnobSpec),
}

/// Проверенное значение ручки любого рода.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StageKnobValue {
    /// Число числовой ручки.
    Number(KnobValue),
    /// Выбранная возможность ручки-выбора.
    Choice(ChoiceId),
}

impl StageKnob {
    /// Имя в наборе настроек.
    pub fn id(&self) -> KnobId {
        match self {
            Self::Number(spec) => spec.id,
            Self::Choice(spec) => spec.id,
        }
    }

    /// Подпись в окне.
    pub fn title(&self) -> &'static str {
        match self {
            Self::Number(spec) => spec.title,
            Self::Choice(spec) => spec.title,
        }
    }

    /// Подсказка.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Number(spec) => spec.hint,
            Self::Choice(spec) => spec.hint,
        }
    }

    /// Род ручки.
    pub fn kind(&self) -> KnobKind {
        match self {
            Self::Number(_) => KnobKind::Number,
            Self::Choice(_) => KnobKind::Choice,
        }
    }

    /// Значение по умолчанию.
    pub fn default_value(&self) -> StageKnobValue {
        match self {
            Self::Number(spec) => StageKnobValue::Number(spec.default_value()),
            Self::Choice(spec) => StageKnobValue::Choice(spec.default),
        }
    }

    /// Описание осмысленно (правила рода — у [`KnobSpec::validate`] и [`ChoiceKnobSpec::validate`]).
    pub fn validate(&self) -> Result<(), KnobSpecError> {
        match self {
            Self::Number(spec) => spec.validate(),
            Self::Choice(spec) => spec.validate(),
        }
    }

    /// Числовое описание (`None` — ручка-выбор).
    pub fn as_number(&self) -> Option<&KnobSpec> {
        match self {
            Self::Number(spec) => Some(spec),
            Self::Choice(_) => None,
        }
    }

    /// Описание выбора (`None` — числовая ручка).
    pub fn as_choice(&self) -> Option<&ChoiceKnobSpec> {
        match self {
            Self::Number(_) => None,
            Self::Choice(spec) => Some(spec),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEIGHT: KnobSpec = KnobSpec {
        id: KnobId("history_weight"),
        title: "Доля прошлого кадра",
        hint: "",
        unit: KnobUnit::Fraction,
        min: 0.0,
        max: 0.9,
        default: 0.5,
        scale: KnobScale::Linear,
    };

    #[test]
    fn value_inside_range_passes_and_outside_or_nan_is_named() {
        assert_eq!(WEIGHT.check(0.9).map(KnobValue::get), Ok(0.9));
        assert_eq!(
            WEIGHT.check(0.95),
            Err(KnobValueError::OutOfRange {
                value: 0.95,
                min: 0.0,
                max: 0.9
            })
        );
        assert!(matches!(WEIGHT.check(f64::NAN), Err(KnobValueError::NotFinite { .. })));
        assert_eq!(WEIGHT.default_value().get(), 0.5);
    }

    #[test]
    fn broken_descriptions_are_refused() {
        assert_eq!(WEIGHT.validate(), Ok(()));
        let default_outside = KnobSpec { default: 2.0, ..WEIGHT };
        assert!(default_outside.validate().is_err());
        let log_from_zero = KnobSpec {
            scale: KnobScale::Logarithmic,
            ..WEIGHT
        };
        assert!(log_from_zero.validate().is_err());
        let camel_name = KnobSpec {
            id: KnobId("HistoryWeight"),
            ..WEIGHT
        };
        assert!(camel_name.validate().is_err());
    }

    #[test]
    fn stage_knob_reports_its_kind_and_default_of_either_kind() {
        let number = StageKnob::Number(WEIGHT);
        assert_eq!(number.id(), WEIGHT.id);
        assert_eq!(number.kind(), KnobKind::Number);
        assert_eq!(number.default_value(), StageKnobValue::Number(WEIGHT.default_value()));
        assert!(number.as_choice().is_none());
        let choice = StageKnob::Choice(crate::choice::tests::SAMPLER);
        assert_eq!(choice.kind(), KnobKind::Choice);
        assert_eq!(choice.default_value(), StageKnobValue::Choice(ChoiceId("bilinear")));
        assert!(choice.as_number().is_none());
    }
}
