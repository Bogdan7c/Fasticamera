//! Переключение политики подачи кадров видоискателя на ходу (решение 53) для сценариев.
//!
//! Владелец политики — `RawFrameStream` (composition root держит один поток). Сценарий A/B
//! (`viewfinder-latency`) обязан менять политику на время окна и вернуть прежнюю при ЛЮБОМ конце
//! сценария — ровно как настройки рендера (`viewfinder_control`) и проба CPU. Поэтому:
//! * сценарий видит только трейт [`ViewfinderPacingControl`] (два намерения: «какая сейчас» и «поставь»),
//!   а не поток целиком — выдать или вернуть кадры через него нельзя;
//! * [`PacingClaim`] запоминает политику, действовавшую ДО первого вмешательства сценария, и отдаёт её
//!   ровно один раз при возврате.

use std::sync::{Mutex, MutexGuard, PoisonError};

use raw_frame_stream::{
    RawFrameStream, RawFrameStreamConfig, RawFrameStreamConfigError, ViewfinderPacing, ViewfinderPacingSwitch,
};

/// Что умеет менять политику подачи (на телефоне — `RawFrameStream`, в тестах — запись).
pub trait ViewfinderPacingControl: Send + Sync {
    /// Действующая политика.
    fn pacing(&self) -> ViewfinderPacing;
    /// Переключает политику; `AlreadyActive` — ничего не изменилось.
    fn switch_to(&self, pacing: ViewfinderPacing) -> ViewfinderPacingSwitch;
}

impl ViewfinderPacingControl for RawFrameStream {
    fn pacing(&self) -> ViewfinderPacing {
        self.viewfinder_pacing()
    }

    fn switch_to(&self, pacing: ViewfinderPacing) -> ViewfinderPacingSwitch {
        self.set_viewfinder_pacing(pacing)
    }
}

/// Нейтральный переключатель запаса кадров `look-ahead` пула для видеостабилизации.
///
/// Оркестратор видеозаписи меняет через него только бюджет пула (`0` или `5` кадров)
/// перед конфигурацией потока и сбрасывает обратно в `0` после `Detach`, не получая
/// доступа к выдаче/возврату самих кадров.
pub trait VideoLookAheadControl: Send + Sync {
    /// Сколько дополнительных кадров удержать в пуле для `look-ahead` (`0..=8`).
    fn set_video_look_ahead_frames(&self, frames: u32) -> Result<(), RawFrameStreamConfigError>;
}

impl VideoLookAheadControl for RawFrameStream {
    fn set_video_look_ahead_frames(&self, frames: u32) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStream::set_video_look_ahead_frames(self, frames)
    }
}

/// Локальный переключатель запаса `look-ahead` для сборок без камеры и unit-тестов.
#[derive(Debug, Default)]
pub struct LocalLookAhead {
    frames: Mutex<u32>,
}

impl LocalLookAhead {
    pub fn new(initial_frames: u32) -> Self {
        Self {
            frames: Mutex::new(initial_frames),
        }
    }

    /// Текущее число забронированных кадров `look-ahead`.
    pub fn frames(&self) -> u32 {
        *self.frames.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl VideoLookAheadControl for LocalLookAhead {
    fn set_video_look_ahead_frames(&self, frames: u32) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStreamConfig::check_video_look_ahead_frames(frames)?;
        *self.frames.lock().unwrap_or_else(PoisonError::into_inner) = frames;
        Ok(())
    }
}

/// Политика без живого потока (сборка без камеры, тесты): просто помнит выбранное значение,
/// повторяя семантику `Switched`/`AlreadyActive` настоящего потока.
#[derive(Debug)]
pub struct LocalPacing {
    current: Mutex<ViewfinderPacing>,
}

impl LocalPacing {
    pub fn new(initial: ViewfinderPacing) -> Self {
        Self {
            current: Mutex::new(initial),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ViewfinderPacing> {
        // Внутри простое Copy-значение: «отравленный» замок не портит его смысла.
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ViewfinderPacingControl for LocalPacing {
    fn pacing(&self) -> ViewfinderPacing {
        *self.lock()
    }

    fn switch_to(&self, pacing: ViewfinderPacing) -> ViewfinderPacingSwitch {
        let mut current = self.lock();
        if *current == pacing {
            return ViewfinderPacingSwitch::AlreadyActive;
        }
        *current = pacing;
        ViewfinderPacingSwitch::Switched
    }
}

/// Учёт вмешательства сценария: какая политика была ДО него. Владелец — `RawStreamServices`.
#[derive(Debug, Default)]
pub struct PacingClaim {
    original: Mutex<Option<ViewfinderPacing>>,
}

impl PacingClaim {
    fn lock(&self) -> MutexGuard<'_, Option<ViewfinderPacing>> {
        self.original.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Запоминает исходную политику, если сценарий вмешивается впервые (повторные вызовы её
    /// не перезаписывают: «исходная» — это то, что было до сценария, а не до очередного окна).
    pub fn remember_original(&self, original: ViewfinderPacing) {
        self.lock().get_or_insert(original);
    }

    /// Забирает исходную политику (`None` — сценарий политику не трогал). После этого учёт пуст.
    pub fn take_original(&self) -> Option<ViewfinderPacing> {
        self.lock().take()
    }
}

#[cfg(test)]
#[path = "viewfinder_pacing_control_tests.rs"]
mod tests;
