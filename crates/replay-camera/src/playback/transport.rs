//! Управление воспроизведением: «сначала», что делать в конце и где сейчас воспроизведение.
//!
//! Команды меняют позицию ([`Director`]) основной камеры; поток подачи замечает это сам и начинает новый поток.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use camera_source::{EndOfMaterial, PlaybackState, PlaybackStatus, PlaybackTransport, WarmUpState};

use super::director::Director;

#[derive(Debug)]
struct State {
    status: PlaybackStatus,
    /// Позиция камеры, которая сейчас на экране.
    active: Option<Arc<Mutex<Director>>>,
    /// Все позиции основной камеры: «что в конце» действует и на те, что сейчас не играют.
    directors: Vec<Arc<Mutex<Director>>>,
    /// Самостоятельные позиции второй камеры (своя сцена или свой отсчёт): команды панели действуют и на них.
    independent: Vec<Weak<Mutex<Director>>>,
}

/// Состояние воспроизведения, общее для панели и потока подачи.
#[derive(Debug)]
pub struct SceneTransport {
    state: Mutex<State>,
}

impl SceneTransport {
    pub(crate) fn new(at_end: EndOfMaterial, frames_total: u64, recorded_fps: f64) -> Self {
        Self {
            state: Mutex::new(State {
                status: PlaybackStatus {
                    state: PlaybackState::NotStarted,
                    lap: 1,
                    frame: 0,
                    frames_total,
                    recorded_fps,
                    delivered_fps: 0.0,
                    lag_ms: 0.0,
                    warm_up: WarmUpState::Unknown,
                    at_end,
                },
                active: None,
                directors: Vec::new(),
                independent: Vec::new(),
            }),
        }
    }

    pub(crate) fn at_end(&self) -> EndOfMaterial {
        self.lock().status.at_end
    }

    /// Новая позиция основной камеры: она подчиняется командам.
    pub(crate) fn register(&self, director: Arc<Mutex<Director>>) {
        self.lock().directors.push(director);
    }

    /// Самостоятельная позиция второй камеры; живёт, пока жива её сессия.
    pub(crate) fn register_independent(&self, director: &Arc<Mutex<Director>>) {
        let mut state = self.lock();
        state.independent.retain(|known| known.strong_count() > 0);
        state.independent.push(Arc::downgrade(director));
    }

    /// Какая позиция сейчас на экране.
    pub(crate) fn activate(&self, director: &Arc<Mutex<Director>>) {
        self.lock().active = Some(Arc::clone(director));
    }

    /// Поток подачи отмечает, что происходит.
    pub(crate) fn update(&self, change: impl FnOnce(&mut PlaybackStatus)) {
        change(&mut self.lock().status);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Состояние меняется целиком под замком: чужая паника не оставляет его наполовину записанным.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Замок позиции: та же оговорка о панике, что у состояния транспорта.
pub(crate) fn lock_director(director: &Mutex<Director>) -> std::sync::MutexGuard<'_, Director> {
    director.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PlaybackTransport for SceneTransport {
    fn restart(&self) {
        let targets: Vec<Arc<Mutex<Director>>> = {
            let state = self.lock();
            let independent = state.independent.iter().filter_map(Weak::upgrade);
            state.active.iter().cloned().chain(independent).collect()
        };
        for director in targets {
            lock_director(&director).restart();
        }
    }

    fn set_end_of_material(&self, at_end: EndOfMaterial) {
        let directors = {
            let mut state = self.lock();
            state.status.at_end = at_end;
            let independent = state.independent.iter().filter_map(Weak::upgrade);
            state.directors.iter().cloned().chain(independent).collect::<Vec<_>>()
        };
        // Замок транспорта отпущен: замок позиции берётся только без него.
        for director in directors {
            lock_director(&director).set_at_end(at_end);
        }
    }

    fn status(&self) -> PlaybackStatus {
        self.lock().status
    }
}
