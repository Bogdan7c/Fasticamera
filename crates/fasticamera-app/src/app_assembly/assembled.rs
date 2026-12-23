//! Собранное приложение (sim-06): что остаётся у того, кто собирал.
//!
//! Всё остальное (рендер, камера, экран, настройки) принадлежит маршрутизатору событий и живёт ровно столько, сколько
//! он: маршрутизатор кончается, когда платформа закрыла очередь событий, и тогда отпускает их.

use shell_contract::turns;
use std::sync::Mutex;
use std::thread::JoinHandle;

use crate::event_router::ScenarioStarter;
use crate::scenario::observing::ObservingScenario;

/// Собранное и запущенное приложение: вход для наблюдающих сценариев, служба снимков, поток маршрутизатора.
pub struct AssembledApp {
    starter: ScenarioStarter,
    /// Служба записи снимков живёт столько же, сколько собранное приложение. На Android оно лежит в статике, а
    /// `Drop` статика в Rust не вызывается НИКОГДА, поэтому там служба живёт весь процесс: точки остановки у
    /// платформы нет (`MainActivity.onDestroy` отключает только платформу, Activity пересоздаётся при смене
    /// конфигурации, и служба обязана это пережить). При смерти процесса черновики (`IS_PENDING = 1`) остаются в
    /// хранилище, их убирает уборка сирот при следующем старте (`still_orphan_sweep`). `None` — работает запасной фейк.
    /// Под `Mutex` ради `Sync` (внутри приёмник канала); замок не берётся: служба только держится живой.
    _still_service: Mutex<Option<photo_output::service::StillService>>,
    router_thread: JoinHandle<()>,
    /// Обмен с рендером о кадрах-эталонах: на ПК прогон снимает им кадры сцены тем же кодом, что телефон.
    #[cfg(not(target_os = "android"))]
    reference_frames: render_loop::reference_frames::SharedReferenceExchange,
    /// Порты прогона сцены на ПК.
    #[cfg(not(target_os = "android"))]
    replay: std::sync::Arc<crate::scene_replay::ReplayParts>,
}

impl AssembledApp {
    pub(super) fn new(
        starter: ScenarioStarter,
        #[cfg(not(target_os = "android"))] reference_frames: render_loop::reference_frames::SharedReferenceExchange,
        still_service: Option<photo_output::service::StillService>,
        router_thread: JoinHandle<()>,
        #[cfg(not(target_os = "android"))] replay: std::sync::Arc<crate::scene_replay::ReplayParts>,
    ) -> Self {
        Self {
            starter,
            #[cfg(not(target_os = "android"))]
            reference_frames,
            _still_service: Mutex::new(still_service),
            router_thread,
            #[cfg(not(target_os = "android"))]
            replay,
        }
    }

    /// Обмен о кадрах-эталонах этого приложения.
    #[cfg(not(target_os = "android"))]
    pub fn reference_frames(&self) -> render_loop::reference_frames::SharedReferenceExchange {
        std::sync::Arc::clone(&self.reference_frames)
    }

    /// Порт действий человека (прогон сцены на ПК).
    #[cfg(not(target_os = "android"))]
    pub fn human_actions(&self) -> crate::scene_replay::HumanActionPort {
        crate::scene_replay::HumanActionPort::new(std::sync::Arc::clone(&self.replay))
    }

    /// Порт прогона: режим, запись, журнал.
    #[cfg(not(target_os = "android"))]
    pub fn run_director(&self) -> crate::scene_replay::RunDirector {
        crate::scene_replay::RunDirector::new(self.human_actions())
    }

    /// Передаёт наблюдающий сценарий маршрутизатору этого приложения.
    pub fn start_observing(&self, scenario: Box<dyn ObservingScenario>) -> Result<(), String> {
        self.starter.start(scenario)
    }

    /// Ждёт конца маршрутизатора и отпускает приложение. Маршрутизатор кончается, когда платформа закрыла очередь
    /// событий (отпустила все отправители); до этого вызов ждёт. На Android не зовётся: приложение живёт весь процесс.
    /// `Err` — маршрутизатор упал так, что поток не вернулся штатно (паника кода самого маршрутизатора уже записана
    /// в лог и сюда не доходит).
    pub fn wait_for_router_exit(self) -> Result<(), RouterThreadLost> {
        let Self {
            starter,
            _still_service: still_service,
            router_thread,
            ..
        } = self;
        // Стартёр — отправитель канала сценариев: отпускаем его до ожидания, чтобы маршрутизатор не держал канал зря.
        drop(starter);
        let outcome = turns::join(router_thread).map_err(|_| RouterThreadLost);
        // Служба снимков останавливается после маршрутизатора: пока он жил, экран мог отдать ей нажатие.
        drop(still_service);
        outcome
    }
}

/// Поток маршрутизатора не вернулся штатно.
#[derive(Debug, thiserror::Error)]
#[error("поток маршрутизатора не вернулся штатно")]
pub struct RouterThreadLost;
