//! Механика одной строки списка: нажатие по всей строке, подсветка, события.
//!
//! Строка не владеет значением: `Activated` и `SwitchToggled` — **просьбы** владельцу значения (экрану).
//! Строка сама своё состояние не меняет; владелец подтверждает его через [`ListRow::set_accessory`], которое
//! событий не порождает (гашение эха, как у остальных элементов).
//!
//! Нажатие — тот же [`PressTracker`], что у кнопки: подсветка сразу при касании, срабатывание по отпусканию
//! внутри зоны, увёл палец — подсветка снята без срабатывания. Область касания — вся рамка строки.

use ui_core::geometry::Rect;
use ui_core::gesture::{GestureData, GestureState};
use ui_core::time::{MonotonicNanos, MotionPreference};

use super::accessory::{RowAccessory, SliderState, SwitchState};
use super::error::ListError;
use super::pill_switch::PillSwitch;
use crate::button::{ButtonState, PressOutcome, PressTracker};
use crate::environment::ElementEnvironment;

/// Что строка просит у владельца значения.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowEvent {
    /// Строку нажали и отпустили: открыть подстраницу или выбрать вариант.
    Activated,
    /// Нажали строку с переключателем: просьба перейти в `to` (тап в любом месте строки, как в iOS).
    SwitchToggled { to: SwitchState },
    /// Тап по интерактивной плашке значения слайдера (открыть ввод с клавиатуры).
    SliderValueTapped,
    /// Тап или перетаскивание по дорожке ползунка (`fraction` в `0.0..=1.0`).
    SliderChanged { fraction: f32 },
}

/// Итог очередного события нажатия строки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowOutcome {
    /// Ничего не изменилось (не перерисовывать).
    Unchanged,
    /// Подсветка включилась или выключилась.
    HighlightChanged(ButtonState),
    /// Строка сработала (подсветка снята).
    Event(RowEvent),
}

/// Что нужно для рисования строки в момент времени.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowVisual {
    /// Подсвечена ли строка пальцем.
    pub highlight: ButtonState,
    /// Положение ползунка 0..1; учитывается только для аксессуара-переключателя.
    pub knob_progress: f32,
}

/// Одна строка списка.
#[derive(Debug, Clone)]
pub struct ListRow {
    tracker: PressTracker,
    frame: Rect,
    accessory: RowAccessory,
    /// Есть только у строки с переключателем.
    switch: Option<PillSwitch>,
}

impl ListRow {
    /// Строка с рамкой `frame` (pt) и аксессуаром `accessory` с момента `now`.
    pub fn new(
        frame: Rect,
        accessory: RowAccessory,
        environment: &ElementEnvironment<'_>,
        now: MonotonicNanos,
    ) -> Result<Self, ListError> {
        let switch = match accessory {
            RowAccessory::Switch(state) => Some(PillSwitch::new(state, environment, now)?),
            RowAccessory::None | RowAccessory::Chevron | RowAccessory::Check(_) | RowAccessory::Slider(_) => None,
        };
        Ok(Self {
            tracker: PressTracker::new(frame, environment.tokens)?,
            frame,
            accessory,
            switch,
        })
    }

    /// Область касания строки: вся её рамка, pt.
    pub fn frame(&self) -> Rect {
        self.frame
    }

    pub fn accessory(&self) -> RowAccessory {
        self.accessory
    }

    /// Рамка изменилась (прокрутка, новая вёрстка). Идущее нажатие не прерывается.
    pub fn set_frame(&mut self, frame: Rect) -> Result<(), ListError> {
        self.tracker.set_frame(frame)?;
        self.frame = frame;
        Ok(())
    }

    /// Владелец значения подтвердил состояние аксессуара. Событий не порождает.
    /// Смена вида (переключатель ↔ другой) — [`ListError::AccessoryKindChanged`], строка не меняется.
    pub fn set_accessory(&mut self, accessory: RowAccessory, now: MonotonicNanos) -> Result<(), ListError> {
        if !self.accessory.same_kind(accessory) {
            return Err(ListError::AccessoryKindChanged);
        }
        if let (Some(switch), RowAccessory::Switch(state)) = (self.switch.as_mut(), accessory) {
            switch.set_state(state, now)?;
        }
        self.accessory = accessory;
        Ok(())
    }

    /// Применить событие `Press` строки. Время не нужно: ползунок поедет, когда владелец подтвердит состояние.
    pub fn handle_press(&mut self, state: GestureState, data: GestureData) -> Result<RowOutcome, ListError> {
        Ok(match self.tracker.handle_press(state, data)? {
            PressOutcome::Unchanged => RowOutcome::Unchanged,
            PressOutcome::StateChanged(highlight) => RowOutcome::HighlightChanged(highlight),
            PressOutcome::Activated => RowOutcome::Event(match self.accessory {
                RowAccessory::Switch(current) => RowEvent::SwitchToggled { to: current.toggled() },
                RowAccessory::None | RowAccessory::Chevron | RowAccessory::Check(_) | RowAccessory::Slider(_) => {
                    RowEvent::Activated
                }
            }),
        })
    }

    /// Проверяет, является ли строка ползунком.
    pub fn is_slider(&self) -> bool {
        matches!(self.accessory, RowAccessory::Slider(_))
    }

    /// Обновляет внутреннее состояние ползунка при подтверждении снимком настроек.
    pub fn set_slider_state(&mut self, state: SliderState) -> Result<(), ListError> {
        if !matches!(self.accessory, RowAccessory::Slider(_)) {
            return Err(ListError::AccessoryKindChanged);
        }
        self.accessory = RowAccessory::Slider(state);
        Ok(())
    }

    /// Состояние для рисования в момент `now`.
    pub fn visual(&self, now: MonotonicNanos) -> RowVisual {
        RowVisual {
            highlight: self.tracker.state(),
            knob_progress: self.switch.as_ref().map_or(0.0, |switch| switch.knob_progress(now)),
        }
    }

    /// Ползунок ещё едет.
    pub fn is_animating(&self, now: MonotonicNanos) -> bool {
        self.switch.as_ref().is_some_and(|switch| switch.is_animating(now))
    }

    /// Reduce Motion переключили на лету.
    pub fn set_motion(&mut self, motion: MotionPreference) {
        if let Some(switch) = self.switch.as_mut() {
            switch.set_motion(motion);
        }
    }
}
