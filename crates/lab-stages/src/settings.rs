//! Набор настроек стенда: какие стадии включены и с какими значениями ручек.
//!
//! # Файл (DN15: одна схема параметров у стенда и продукта)
//! JSON, как конфиг продукта (`RuntimeConfig`): поля без лишних ключей (`deny_unknown_fields`), порядок ключей
//! ручек стабилен.
//! ```json
//! {
//!   "format": "fasticamera-lab-settings",
//!   "version": 1,
//!   "stages": [
//!     { "stage": "teaching_echo", "enabled": true, "knobs": { "history_weight": 0.5 } },
//!     { "stage": "temporal_noise_check", "enabled": true,
//!       "knobs": { "strictness": 2.0, "sampler": "catmull_rom", "alignment": "gyro_and_image" } }
//!   ]
//! }
//! ```
//! Значение числовой ручки — число, ручки-выбора — имя возможности (строка, [`crate::ChoiceId`]).
//!
//! # Версия
//! Ручки-выборы добавлены в сессии 05 без смены версии (остаётся 1): старые файлы (только числа) читаются как
//! прежде, новых ключей нет (`deny_unknown_fields` по-прежнему ловит лишние), а новое — только значение-строка в
//! уже существующей карте `knobs`. Старый стенд на таком файле честно падает с ошибкой разбора, а не молчит.
//! Продукт позже читает тот же список стадий в своей секции конфига (сессии 08–09 плана `denoise`).
//!
//! # Правила чтения
//! * Неизвестная стадия или ручка — ошибка с именем (не молчаливый пропуск: значит, набор сохранён другой
//!   версией стадий).
//! * Ручка, которой нет в файле, — своё умолчание; стадия, которой нет в файле, — выключена с умолчаниями.
//!   Так новая стадия в реестре не меняет картинку старых наборов.
//! * Порядок стадий в цепочке — порядок реестра, а не файла (порядок стадий — решение стадий, не набора).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::choice::ChoiceId;
use crate::descriptor::{StageDescriptor, StageId};
use crate::knob::{KnobId, KnobKind, KnobValue, KnobValueError, StageKnob, StageKnobValue};
use crate::registry::StageRegistry;
use crate::stage::StageKnobs;

/// Метка формата в файле набора.
pub const SETTINGS_FORMAT: &str = "fasticamera-lab-settings";
/// Версия формата файла набора.
pub const SETTINGS_VERSION: u32 = 1;

/// Включена ли стадия в наборе.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageActivity {
    /// Стадия работает в цепочке.
    Enabled,
    /// Стадия пропущена (её ручки помнятся).
    Disabled,
}

/// Настройки одной стадии в наборе.
#[derive(Debug, Clone, PartialEq)]
pub struct StageSettings {
    descriptor: &'static StageDescriptor,
    activity: StageActivity,
    knobs: StageKnobs,
}

impl StageSettings {
    fn defaults(descriptor: &'static StageDescriptor) -> Self {
        Self {
            descriptor,
            activity: StageActivity::Disabled,
            knobs: StageKnobs::defaults(descriptor),
        }
    }

    /// Описание стадии.
    pub fn descriptor(&self) -> &'static StageDescriptor {
        self.descriptor
    }

    /// Включена ли стадия.
    pub fn activity(&self) -> StageActivity {
        self.activity
    }

    /// Значения ручек.
    pub fn knobs(&self) -> &StageKnobs {
        &self.knobs
    }
}

/// Ошибка набора настроек.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// Файл не JSON или не той формы.
    #[error("набор настроек: {0}")]
    Json(#[from] serde_json::Error),
    /// Не файл набора стенда.
    #[error("набор настроек: формат `{found}`, ожидался `{SETTINGS_FORMAT}`")]
    WrongFormat {
        /// Что в файле.
        found: String,
    },
    /// Версия, которую этот стенд не знает.
    #[error("набор настроек: версия {found}, этот стенд читает {SETTINGS_VERSION}")]
    UnsupportedVersion {
        /// Что в файле.
        found: u32,
    },
    /// Стадии с таким именем нет в реестре.
    #[error("набор настроек: неизвестная стадия `{stage}`")]
    UnknownStage {
        /// Имя из файла.
        stage: String,
    },
    /// Стадия упомянута дважды.
    #[error("набор настроек: стадия `{stage}` встречается дважды")]
    DuplicateStage {
        /// Имя.
        stage: String,
    },
    /// У стадии нет такой ручки.
    #[error("набор настроек: у стадии `{stage}` нет ручки `{knob}`")]
    UnknownKnob {
        /// Стадия.
        stage: String,
        /// Имя ручки из файла.
        knob: String,
    },
    /// Число не годится ручке.
    #[error("набор настроек: ручка `{stage}.{knob}`: {source}")]
    BadKnobValue {
        /// Стадия.
        stage: String,
        /// Ручка.
        knob: String,
        /// Почему.
        source: KnobValueError,
    },
}

/// Чем различаются два набора (для сравнения «набор A ↔ набор B» в окне).
#[derive(Debug, Clone, PartialEq)]
pub enum SettingDifference {
    /// Стадия включена в одном наборе и выключена в другом.
    Activity {
        /// Стадия.
        stage: StageId,
        /// В первом наборе.
        first: StageActivity,
        /// Во втором наборе.
        second: StageActivity,
    },
    /// Числовая ручка стоит по-разному.
    Knob {
        /// Стадия.
        stage: StageId,
        /// Ручка.
        knob: KnobId,
        /// В первом наборе.
        first: KnobValue,
        /// Во втором наборе.
        second: KnobValue,
    },
    /// Ручка-выбор стоит по-разному.
    Choice {
        /// Стадия.
        stage: StageId,
        /// Ручка.
        knob: KnobId,
        /// В первом наборе.
        first: ChoiceId,
        /// Во втором наборе.
        second: ChoiceId,
    },
}

/// Набор настроек: все стадии реестра в его порядке (см. модуль).
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsSet {
    stages: Vec<StageSettings>,
}

/// Файл набора как есть (раскладка JSON).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    format: String,
    version: u32,
    stages: Vec<StageEntryFile>,
}

/// Стадия в файле набора.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageEntryFile {
    stage: String,
    enabled: bool,
    knobs: BTreeMap<String, KnobFileValue>,
}

/// Значение ручки в файле: число числовой ручки или имя возможности ручки-выбора.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum KnobFileValue {
    /// Число.
    Number(f64),
    /// Имя возможности.
    Choice(String),
}

impl KnobFileValue {
    /// Значение как есть, текстом (для сообщения «не тот род»).
    fn describe(&self) -> String {
        match self {
            Self::Number(value) => format!("число {value}"),
            Self::Choice(option) => format!("строка «{option}»"),
        }
    }
}

impl From<StageKnobValue> for KnobFileValue {
    fn from(value: StageKnobValue) -> Self {
        match value {
            StageKnobValue::Number(number) => Self::Number(number.get()),
            StageKnobValue::Choice(option) => Self::Choice(option.0.to_owned()),
        }
    }
}

impl SettingsSet {
    /// Все стадии реестра выключены, ручки по умолчанию: картинка как в продукте.
    pub fn defaults(registry: &StageRegistry) -> Self {
        Self {
            stages: registry
                .factories()
                .iter()
                .map(|factory| StageSettings::defaults(factory.descriptor))
                .collect(),
        }
    }

    /// Читает набор из JSON и проверяет по реестру (правила — в модуле).
    pub fn from_json(text: &str, registry: &StageRegistry) -> Result<Self, SettingsError> {
        let file: SettingsFile = serde_json::from_str(text)?;
        if file.format != SETTINGS_FORMAT {
            return Err(SettingsError::WrongFormat { found: file.format });
        }
        if file.version != SETTINGS_VERSION {
            return Err(SettingsError::UnsupportedVersion { found: file.version });
        }
        let mut set = Self::defaults(registry);
        let mut seen: Vec<String> = Vec::new();
        for entry in file.stages {
            if seen.contains(&entry.stage) {
                return Err(SettingsError::DuplicateStage { stage: entry.stage });
            }
            let Some(settings) = set
                .stages
                .iter_mut()
                .find(|settings| settings.descriptor.id.0 == entry.stage)
            else {
                return Err(SettingsError::UnknownStage { stage: entry.stage });
            };
            apply_entry(settings, &entry)?;
            seen.push(entry.stage);
        }
        Ok(set)
    }

    /// Пишет набор в JSON (все стадии, все ручки — файл самодостаточен).
    pub fn to_json(&self) -> Result<String, SettingsError> {
        let file = SettingsFile {
            format: SETTINGS_FORMAT.to_owned(),
            version: SETTINGS_VERSION,
            stages: self
                .stages
                .iter()
                .map(|settings| StageEntryFile {
                    stage: settings.descriptor.id.0.to_owned(),
                    enabled: settings.activity == StageActivity::Enabled,
                    knobs: settings
                        .knobs
                        .iter()
                        .map(|(knob, value)| (knob.0.to_owned(), KnobFileValue::from(value)))
                        .collect(),
                })
                .collect(),
        };
        Ok(serde_json::to_string_pretty(&file)?)
    }

    /// Стадии в порядке цепочки.
    pub fn stages(&self) -> &[StageSettings] {
        &self.stages
    }

    /// Настройки стадии; `None` — стадии нет в реестре этого набора.
    pub fn stage(&self, stage: StageId) -> Option<&StageSettings> {
        self.stages.iter().find(|settings| settings.descriptor.id == stage)
    }

    /// Включает или выключает стадию (стадии нет в наборе — `UnknownStage`).
    pub fn set_activity(&mut self, stage: StageId, activity: StageActivity) -> Result<(), SettingsError> {
        let settings = self.stage_mut(stage)?;
        settings.activity = activity;
        Ok(())
    }

    /// Ставит числовую ручку (с проверкой по описанию; ручка-выбор — ошибка рода).
    pub fn set_knob(&mut self, stage: StageId, knob: KnobId, value: f64) -> Result<KnobValue, SettingsError> {
        let settings = self.stage_mut(stage)?;
        let spec = knob_spec(settings.descriptor, knob.0)?;
        let checked = check_file_value(spec, &KnobFileValue::Number(value))
            .map_err(|source| bad_value(stage.0, knob.0, source))?;
        settings.knobs.set(knob, checked);
        match checked {
            StageKnobValue::Number(number) => Ok(number),
            // Недостижимо: число прошло проверку только у числовой ручки.
            StageKnobValue::Choice(_) => Err(bad_value(
                stage.0,
                knob.0,
                KnobValueError::WrongKind {
                    expected: KnobKind::Number,
                    found: format!("число {value}"),
                },
            )),
        }
    }

    /// Ставит ручку-выбор по имени возможности (неизвестное имя — ошибка с ним; числовая ручка — ошибка рода).
    pub fn set_choice(&mut self, stage: StageId, knob: KnobId, option: &str) -> Result<ChoiceId, SettingsError> {
        let settings = self.stage_mut(stage)?;
        let spec = knob_spec(settings.descriptor, knob.0)?;
        let checked = check_file_value(spec, &KnobFileValue::Choice(option.to_owned()))
            .map_err(|source| bad_value(stage.0, knob.0, source))?;
        settings.knobs.set(knob, checked);
        match checked {
            StageKnobValue::Choice(chosen) => Ok(chosen),
            // Недостижимо: строка прошла проверку только у ручки-выбора.
            StageKnobValue::Number(_) => Err(bad_value(
                stage.0,
                knob.0,
                KnobValueError::WrongKind {
                    expected: KnobKind::Choice,
                    found: format!("строка «{option}»"),
                },
            )),
        }
    }

    /// Возвращает ручки стадии к умолчаниям (включённость не трогает).
    pub fn reset_knobs(&mut self, stage: StageId) -> Result<(), SettingsError> {
        let settings = self.stage_mut(stage)?;
        settings.knobs = StageKnobs::defaults(settings.descriptor);
        Ok(())
    }

    /// Есть ли включённые стадии (нет — цепочка идёт без шва, как в продукте).
    pub fn has_enabled_stages(&self) -> bool {
        self.stages
            .iter()
            .any(|settings| settings.activity == StageActivity::Enabled)
    }

    /// Различия с другим набором того же реестра, в порядке стадий и ручек.
    pub fn differences(&self, other: &Self) -> Vec<SettingDifference> {
        let mut differences = Vec::new();
        for mine in &self.stages {
            let Some(theirs) = other.stage(mine.descriptor.id) else {
                continue;
            };
            if mine.activity != theirs.activity {
                differences.push(SettingDifference::Activity {
                    stage: mine.descriptor.id,
                    first: mine.activity,
                    second: theirs.activity,
                });
            }
            for (knob, first) in mine.knobs.iter() {
                let Some(second) = theirs.knobs.get(knob) else {
                    continue;
                };
                match (first, second) {
                    (StageKnobValue::Number(first), StageKnobValue::Number(second)) if first != second => {
                        differences.push(SettingDifference::Knob {
                            stage: mine.descriptor.id,
                            knob,
                            first,
                            second,
                        });
                    }
                    (StageKnobValue::Choice(first), StageKnobValue::Choice(second)) if first != second => {
                        differences.push(SettingDifference::Choice {
                            stage: mine.descriptor.id,
                            knob,
                            first,
                            second,
                        });
                    }
                    // Одинаковые значения; разного рода у одной ручки одного реестра не бывает.
                    _ => {}
                }
            }
        }
        differences
    }

    fn stage_mut(&mut self, stage: StageId) -> Result<&mut StageSettings, SettingsError> {
        self.stages
            .iter_mut()
            .find(|settings| settings.descriptor.id == stage)
            .ok_or_else(|| SettingsError::UnknownStage {
                stage: stage.0.to_owned(),
            })
    }
}

/// Переносит стадию из файла в набор: включённость и каждую ручку с проверкой.
fn apply_entry(settings: &mut StageSettings, entry: &StageEntryFile) -> Result<(), SettingsError> {
    settings.activity = if entry.enabled {
        StageActivity::Enabled
    } else {
        StageActivity::Disabled
    };
    for (name, value) in &entry.knobs {
        let spec = knob_spec(settings.descriptor, name)?;
        let checked = check_file_value(spec, value).map_err(|source| SettingsError::BadKnobValue {
            stage: entry.stage.clone(),
            knob: name.clone(),
            source,
        })?;
        settings.knobs.set(spec.id(), checked);
    }
    Ok(())
}

/// Описание ручки стадии по имени из набора (нет — ошибка с именами стадии и ручки).
fn knob_spec(descriptor: &'static StageDescriptor, name: &str) -> Result<&'static StageKnob, SettingsError> {
    descriptor.knob(name).ok_or_else(|| SettingsError::UnknownKnob {
        stage: descriptor.id.0.to_owned(),
        knob: name.to_owned(),
    })
}

/// Проверяет значение по описанию ручки: род (число или выбор) и диапазон или имя возможности.
fn check_file_value(spec: &StageKnob, value: &KnobFileValue) -> Result<StageKnobValue, KnobValueError> {
    match (spec, value) {
        (StageKnob::Number(number), KnobFileValue::Number(given)) => number.check(*given).map(StageKnobValue::Number),
        (StageKnob::Choice(choice), KnobFileValue::Choice(given)) => choice.check(given).map(StageKnobValue::Choice),
        (StageKnob::Number(_), KnobFileValue::Choice(_)) => Err(KnobValueError::WrongKind {
            expected: KnobKind::Number,
            found: value.describe(),
        }),
        (StageKnob::Choice(_), KnobFileValue::Number(_)) => Err(KnobValueError::WrongKind {
            expected: KnobKind::Choice,
            found: value.describe(),
        }),
    }
}

/// Ошибка значения с именами стадии и ручки.
fn bad_value(stage: &str, knob: &str, source: KnobValueError) -> SettingsError {
    SettingsError::BadKnobValue {
        stage: stage.to_owned(),
        knob: knob.to_owned(),
        source,
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
