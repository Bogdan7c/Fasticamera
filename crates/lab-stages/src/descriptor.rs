//! Описание стадии: имя, подписи, ручки и входы. Это статические данные: окно стенда строит по ним панель
//! ручек, набор настроек проверяет по ним имена и диапазоны.

use std::fmt;

use isp_vulkan::quality::MosaicStageAccess;

use crate::knob::{KnobSpecError, StageKnob};

/// Имя стадии в наборе настроек: латиница, `snake_case`. Переименование ломает сохранённые наборы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StageId(pub &'static str);

impl fmt::Display for StageId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Что стадия берёт на вход, кроме самой мозаики.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageInput {
    /// Паспорт кадра: выдержка, ISO и модель шума кадра (`crate::StageFrameFacts`, `LabStage::prepare_frame`).
    FramePassport,
    /// Движение камеры между прошлым обработанным кадром и этим. Владелец цепочки считает его только для стадий,
    /// объявивших этот вход, и только тот ответ, что стадия попросила (`LabStage::motion_demand`).
    CameraMotion,
    /// Память прошлых кадров: стадия держит её сама и сбрасывает по [`crate::MemoryReset`].
    PreviousFrames,
    /// Карта накопления предыдущей временной стадии («сколько кадров сложилось» по ячейкам 2×2).
    AccumulationMap,
}

/// Описание стадии.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageDescriptor {
    /// Имя в наборе настроек.
    pub id: StageId,
    /// Подпись в окне (по-русски).
    pub title: &'static str,
    /// Подсказка: что делает стадия.
    pub hint: &'static str,
    /// Ручки (числа и выборы) в порядке показа.
    pub knobs: &'static [StageKnob],
    /// Входы сверх мозаики.
    pub inputs: &'static [StageInput],
    /// Как стадия обращается с мозаикой: поэлементно на месте или читая соседей. Единственный источник режима:
    /// реализация `MosaicStage::access` стадии отдаёт это поле, цепочка стенда раскладывает буферы по нему.
    pub access: MosaicStageAccess,
}

impl StageDescriptor {
    /// Ручка по имени из набора настроек.
    pub fn knob(&self, name: &str) -> Option<&'static StageKnob> {
        self.knobs.iter().find(|knob| knob.id().0 == name)
    }

    /// Объявлен ли вход `input` (владелец стадии готовит только объявленные входы: движение камеры, например,
    /// не считается для стадии, которая его не объявила).
    pub fn declares(&self, input: StageInput) -> bool {
        self.inputs.contains(&input)
    }

    /// Держит ли стадия память прошлых кадров (её сбрасывают перемотка и смена потока).
    pub fn keeps_previous_frames(&self) -> bool {
        self.declares(StageInput::PreviousFrames)
    }

    /// Описание осмысленно: каждая ручка верна сама по себе, имена ручек не повторяются.
    pub fn validate(&self) -> Result<(), KnobSpecError> {
        for (position, knob) in self.knobs.iter().enumerate() {
            knob.validate()?;
            if self.knobs[..position].iter().any(|earlier| earlier.id() == knob.id()) {
                return Err(KnobSpecError {
                    knob: knob.id(),
                    what: format!("имя повторяется в стадии `{}`", self.id),
                });
            }
        }
        Ok(())
    }
}
