//! Ручка-выбор: одна из названных возможностей там, где числом смысл не выразить (способ выборки истории,
//! правило совмещения кадров).
//!
//! # Почему имя, а не номер
//! В наборе настроек выбор хранится стабильным именем возможности ([`ChoiceId`], латиница `snake_case`). Номер
//! возможности сломал бы сохранённые наборы при любой перестановке или вставке возможностей в описании стадии, а
//! имя — только при переименовании, и тогда чтение набора — ошибка с этим именем, а не молчаливая подмена.

use std::fmt;

use crate::knob::{KnobId, KnobSpecError, KnobValueError, is_snake_case};

/// Имя возможности в наборе настроек: латиница, `snake_case`. Переименование ломает сохранённые наборы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChoiceId(pub &'static str);

impl fmt::Display for ChoiceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Одна возможность ручки-выбора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChoiceOption {
    /// Имя в наборе настроек.
    pub id: ChoiceId,
    /// Подпись в окне (по-русски).
    pub title: &'static str,
    /// Подсказка: что значит эта возможность простыми словами.
    pub hint: &'static str,
}

/// Описание ручки-выбора (статические данные стадии).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChoiceKnobSpec {
    /// Имя ручки в наборе настроек.
    pub id: KnobId,
    /// Подпись в окне (по-русски).
    pub title: &'static str,
    /// Подсказка: что выбирает ручка.
    pub hint: &'static str,
    /// Возможности в порядке показа.
    pub options: &'static [ChoiceOption],
    /// Возможность по умолчанию (одна из `options`).
    pub default: ChoiceId,
}

impl ChoiceKnobSpec {
    /// Проверяет имя возможности из набора настроек. Неизвестное имя — ошибка с ним и со списком известных.
    pub fn check(&self, option: &str) -> Result<ChoiceId, KnobValueError> {
        self.options
            .iter()
            .find(|candidate| candidate.id.0 == option)
            .map(|candidate| candidate.id)
            .ok_or_else(|| KnobValueError::UnknownOption {
                option: option.to_owned(),
                known: self.known_options(),
            })
    }

    /// Возможность по имени (`None` — у ручки такой нет).
    pub fn option(&self, id: ChoiceId) -> Option<&'static ChoiceOption> {
        self.options.iter().find(|candidate| candidate.id == id)
    }

    /// Имена возможностей через запятую (для сообщений об ошибке).
    pub fn known_options(&self) -> String {
        self.options
            .iter()
            .map(|candidate| candidate.id.0)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Описание осмысленно: имя ручки и возможностей — `snake_case`, возможности есть и не повторяются, умолчание —
    /// одна из них.
    pub fn validate(&self) -> Result<(), KnobSpecError> {
        let fail = |what: String| Err(KnobSpecError { knob: self.id, what });
        if !is_snake_case(self.id.0) {
            return fail("имя — латиница snake_case".to_owned());
        }
        if self.options.is_empty() {
            return fail("у выбора нет ни одной возможности".to_owned());
        }
        for (position, option) in self.options.iter().enumerate() {
            if !is_snake_case(option.id.0) {
                return fail(format!("имя возможности `{}` — не латиница snake_case", option.id));
            }
            if self.options[..position].iter().any(|earlier| earlier.id == option.id) {
                return fail(format!("возможность `{}` повторяется", option.id));
            }
        }
        if self.option(self.default).is_none() {
            return fail(format!("умолчание `{}` — не одна из возможностей", self.default));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const OPTIONS: [ChoiceOption; 2] = [
        ChoiceOption {
            id: ChoiceId("nearest"),
            title: "Ближайший",
            hint: "",
        },
        ChoiceOption {
            id: ChoiceId("bilinear"),
            title: "Билинейная",
            hint: "",
        },
    ];

    /// Образец выбора для тестов модуля ручек.
    pub(crate) const SAMPLER: ChoiceKnobSpec = ChoiceKnobSpec {
        id: KnobId("sampler"),
        title: "Выборка",
        hint: "",
        options: &OPTIONS,
        default: ChoiceId("bilinear"),
    };

    #[test]
    fn known_option_passes_and_unknown_is_named_with_the_known_list() {
        assert_eq!(SAMPLER.check("nearest"), Ok(ChoiceId("nearest")));
        assert_eq!(
            SAMPLER.check("cubic"),
            Err(KnobValueError::UnknownOption {
                option: "cubic".to_owned(),
                known: "nearest, bilinear".to_owned(),
            })
        );
        let message = SAMPLER.check("cubic").unwrap_err().to_string();
        assert!(message.contains("cubic") && message.contains("nearest"), "{message}");
    }

    #[test]
    fn broken_choice_descriptions_are_refused() {
        assert_eq!(SAMPLER.validate(), Ok(()));
        let default_outside = ChoiceKnobSpec {
            default: ChoiceId("cubic"),
            ..SAMPLER
        };
        assert!(default_outside.validate().is_err());
        let empty = ChoiceKnobSpec {
            options: &[],
            ..SAMPLER
        };
        assert!(empty.validate().is_err());
        static TWICE: [ChoiceOption; 2] = [OPTIONS[0], OPTIONS[0]];
        let repeated = ChoiceKnobSpec {
            options: &TWICE,
            default: ChoiceId("nearest"),
            ..SAMPLER
        };
        assert!(repeated.validate().is_err());
        static CAMEL: [ChoiceOption; 1] = [ChoiceOption {
            id: ChoiceId("CatmullRom"),
            title: "",
            hint: "",
        }];
        let camel = ChoiceKnobSpec {
            options: &CAMEL,
            default: ChoiceId("CatmullRom"),
            ..SAMPLER
        };
        assert!(camel.validate().is_err());
    }
}
