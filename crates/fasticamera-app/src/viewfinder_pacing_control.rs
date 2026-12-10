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
    RawFrameStream, RawFrameStreamConfig, RawFrameStreamConfigError, VideoPoolDemand, ViewfinderPacing,
    ViewfinderPacingSwitch,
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

/// Нейтральный переключатель потребности пула кадров взведённого видеопути (FixB2).
///
/// ЕДИНСТВЕННЫЙ способ приложения менять размер видеозапаса пула `RawFrameStream`: взвод отдаёт потоку потребность
/// целиком (запас под самый глубокий режим стабилизации + кадры шагов в полёте, см. `armed_pool_demand`), снятие
/// взвода возвращает базу потока `PHOTO` (`VideoPoolPlan::photo_baseline`: шаги в полёте под QuickTake и look-ahead под `VIDEO` на потоке фото). Через трейт
/// нельзя ни выдать, ни вернуть сами кадры.
///
/// Потребность вступает в силу со СЛЕДУЮЩЕГО начала потока камеры (`begin_stream`): пул фиксируется там. Поэтому
/// владелец взвода обязан поставить её ДО перенастройки камеры, а не после.
pub trait VideoPoolDemandControl: Send + Sync {
    /// Задаёт потребность целиком и атомарно: либо принято и look-ahead, и шаги в полёте, либо не изменилось ничего.
    fn set_video_pool_demand(&self, demand: VideoPoolDemand) -> Result<(), RawFrameStreamConfigError>;
}

impl VideoPoolDemandControl for RawFrameStream {
    fn set_video_pool_demand(&self, demand: VideoPoolDemand) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStream::set_video_pool_demand(self, demand)
    }
}

/// Локальный переключатель потребности пула для сборок без камеры и unit-тестов. Повторяет проверку границ
/// настоящего потока (иначе тест принял бы то, что поток отверг бы).
#[derive(Debug, Default)]
pub struct LocalVideoPoolDemand {
    demand: Mutex<VideoPoolDemand>,
}

impl LocalVideoPoolDemand {
    pub fn new(initial: VideoPoolDemand) -> Self {
        Self {
            demand: Mutex::new(initial),
        }
    }

    /// Действующая потребность.
    pub fn demand(&self) -> VideoPoolDemand {
        *self.demand.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl VideoPoolDemandControl for LocalVideoPoolDemand {
    fn set_video_pool_demand(&self, demand: VideoPoolDemand) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStreamConfig::check_video_look_ahead_frames(demand.look_ahead_frames)?;
        RawFrameStreamConfig::check_video_in_flight_frames(demand.in_flight_frames)?;
        *self.demand.lock().unwrap_or_else(PoisonError::into_inner) = demand;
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
