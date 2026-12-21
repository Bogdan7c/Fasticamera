//! Клавиши ПК вместо кнопок телефона (FR116).
//!
//! * `PageUp` / `PageDown` — громкость вверх / вниз (затвор): `ShellEvent::HardwareKey`;
//! * `Ctrl` + стрелки — поворот телефона: `ShellEvent::DeviceOrientation`.
//!
//! Раскладка стрелок: Ctrl+↑ — портрет (телефон «стоит»), Ctrl+↓ — вверх ногами, Ctrl+← —
//! `LandscapeLeft` (телефон повёрнут против часовой, верх смотрит влево, как называет
//! `shell_contract::orientation`), Ctrl+→ — `LandscapeRight` (верх смотрит вправо). Сторона стрелки
//! совпадает со стороной, куда уходит верх телефона.
//!
//! Автоповтор: операционная система шлёт повторные нажатия как обычные `Pressed`; номер повтора
//! (`AutoRepeat { count }`) ведёт [`KeyTranslator`] сам. Ориентация приходит событием только при смене
//! (контракт `shell_contract::motion`), поэтому повтор той же стрелки ничего не шлёт.

use std::collections::HashMap;

use shell_contract::clock::MonotonicNanos;
use shell_contract::event::ShellEvent;
use shell_contract::hardware_key::{HardwareKey, HardwareKeyEvent, KeyPhase, KeyRepeat};
use shell_contract::orientation::DeviceOrientation;

use super::pointer::ButtonState;

/// Клавиши, которые настольная сборка понимает.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopKey {
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
}

impl DesktopKey {
    /// Кнопка телефона, которую заменяет клавиша (без учёта Ctrl).
    fn hardware_key(self) -> Option<HardwareKey> {
        match self {
            DesktopKey::PageUp => Some(HardwareKey::VolumeUp),
            DesktopKey::PageDown => Some(HardwareKey::VolumeDown),
            DesktopKey::ArrowUp | DesktopKey::ArrowDown | DesktopKey::ArrowLeft | DesktopKey::ArrowRight => None,
        }
    }

    /// Ориентация, которую задаёт стрелка с Ctrl.
    fn orientation(self) -> Option<DeviceOrientation> {
        match self {
            DesktopKey::ArrowUp => Some(DeviceOrientation::Portrait),
            DesktopKey::ArrowDown => Some(DeviceOrientation::PortraitUpsideDown),
            DesktopKey::ArrowLeft => Some(DeviceOrientation::LandscapeLeft),
            DesktopKey::ArrowRight => Some(DeviceOrientation::LandscapeRight),
            DesktopKey::PageUp | DesktopKey::PageDown => None,
        }
    }
}

/// Переход клавиши.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEdge {
    /// Нажата (в том числе автоповтор системы).
    Down,
    /// Отпущена.
    Up,
}

/// Преобразователь «клавиши ПК → события телефона».
#[derive(Debug)]
pub struct KeyTranslator {
    /// Зажатые сейчас кнопки громкости и число автоповторов каждой.
    held_volume_keys: HashMap<HardwareKey, u32>,
    /// Ориентация, о которой приложение уже знает (в начале — портрет).
    reported_orientation: DeviceOrientation,
}

impl Default for KeyTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyTranslator {
    pub fn new() -> Self {
        Self {
            held_volume_keys: HashMap::new(),
            reported_orientation: DeviceOrientation::Portrait,
        }
    }

    /// Обрабатывает переход клавиши; `ctrl` — зажат ли Ctrl в этот момент.
    pub fn handle(
        &mut self,
        key: DesktopKey,
        edge: KeyEdge,
        ctrl: ButtonState,
        now: MonotonicNanos,
    ) -> Option<ShellEvent> {
        if let Some(volume_key) = key.hardware_key() {
            return self.volume_event(volume_key, edge, now);
        }
        // Стрелки поворачивают телефон только вместе с Ctrl и только по нажатию.
        if ctrl != ButtonState::Pressed || edge != KeyEdge::Down {
            return None;
        }
        let orientation = key.orientation()?;
        if orientation == self.reported_orientation {
            return None;
        }
        self.reported_orientation = orientation;
        Some(ShellEvent::DeviceOrientation(orientation))
    }

    /// Окно потеряло фокус: все зажатые кнопки громкости отпускаются (иначе удержание затвора «залипнет»).
    pub fn release_all(&mut self, now: MonotonicNanos) -> Vec<ShellEvent> {
        let mut held: Vec<HardwareKey> = self.held_volume_keys.keys().copied().collect();
        // Порядок событий не должен зависеть от хэш-таблицы.
        held.sort_by_key(|key| *key == HardwareKey::VolumeDown);
        self.held_volume_keys.clear();
        held.into_iter()
            .map(|key| ShellEvent::HardwareKey(hardware_event(key, KeyPhase::Released, KeyRepeat::Initial, now)))
            .collect()
    }

    fn volume_event(&mut self, key: HardwareKey, edge: KeyEdge, now: MonotonicNanos) -> Option<ShellEvent> {
        let event = match edge {
            KeyEdge::Down => {
                let repeat = match self.held_volume_keys.get_mut(&key) {
                    Some(count) => {
                        *count += 1;
                        KeyRepeat::AutoRepeat { count: *count }
                    }
                    None => {
                        self.held_volume_keys.insert(key, 0);
                        KeyRepeat::Initial
                    }
                };
                hardware_event(key, KeyPhase::Pressed, repeat, now)
            }
            KeyEdge::Up => {
                // Отпускание клавиши, нажатие которой мы не видели (фокус вернулся позже), не шлём.
                self.held_volume_keys.remove(&key)?;
                hardware_event(key, KeyPhase::Released, KeyRepeat::Initial, now)
            }
        };
        Some(ShellEvent::HardwareKey(event))
    }
}

fn hardware_event(key: HardwareKey, phase: KeyPhase, repeat: KeyRepeat, time: MonotonicNanos) -> HardwareKeyEvent {
    HardwareKeyEvent {
        key,
        phase,
        repeat,
        time,
    }
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
