//! Сборка настоящего снимка: служба записи, сервис снимка, таблица «снимок → экран» и шов к рендеру.
//!
//! Модуль нейтрален к платформе: платформенные сервисы (MediaStore, кодеры, звук) и шов к рендеру приходят
//! готовыми трейтами, поэтому весь путь «нажатие → план рендеру → события → файл → экран» проверяется на ПК
//! настоящей службой `photo-output` с подделками оболочки и рендера. Android-обвязка (`shell_wiring`) только
//! подставляет настоящие сервисы.
//!
//! ```text
//! экран ─ShotRequest─▶ StillCaptureService ─Begin(plan, events)─▶ поток рендера
//!                          │ try_admit/begin_still                      │ DevelopEvent
//!                          ▼                                            ▼
//!                   StillService (рабочий поток) ◀─DevelopEventForwarder─┘
//!                          │ StillPhase                  ▲
//!                          ▼                             └─ Target(offer) ◀─ RenderTargetRoute
//!                   StillScreenLedger ─CaptureSecured / CaptureFinished─▶ канал входа ТЕКУЩЕГО экрана
//! ```
//!
//! Владение: [`StillService`] держит рабочий поток, его `Drop` останавливает поток (до `shutdown_timeout_ms`),
//! поэтому владелец — процессная обвязка, а не экран и не поток рендера.

use std::sync::Arc;

use android_shell::still_orphan_sweep::OrphanSweepReport;
use camera_core::flash_status::FlashStillReport;
use photo_output::service::{
    CameraCatalog, StillFileFormats, StillService, StillServiceDeps, StillServiceHandle, StillServiceStartError,
    StillServiceStats, WallClock,
};
use shell_contract::still_media::{HeifEncoderService, JpegCompressor, MediaStoreService, ShutterSoundService};
use shell_contract::time_source::SharedTimeSource;

use crate::camera_screen_capture::{CaptureCompletionSlot, CaptureService};
use crate::camera_screen_config::CameraScreenConfig;
use crate::capture_backend::{
    CaptureBackend, CaptureDiagnostics, CaptureMode, CaptureMonitor, CaptureWiring, RealBackendParts, RealDiagnostics,
};
use crate::flash_camera_port::FlashCameraPort;
use crate::flash_still_relay::FlashStillRelay;
use crate::photo_config::PhotoConfig;
use crate::still_capture_service::{FlashRouteEntry, StillCaptureParts, StillCaptureService};
use crate::still_choice_log::ChoiceEntry;
use crate::still_event_forwarder::DevelopEventForwarder;
use crate::still_phase_log::{PhaseBatch, PhaseCursor};
use crate::still_plan_settings::StillPlanSettingsSource;
use crate::still_render_port::{RenderTargetRoute, StillRenderPort};
use crate::still_screen_ledger::{StillScreenLedger, StillThumbnailSink};

/// Откуда диагностика берёт итог уборки осиротевших черновиков (на телефоне — MediaStore-сервис оболочки).
pub trait OrphanSweepSource: Send + Sync {
    fn orphan_sweep_report(&self) -> OrphanSweepReport;
}

/// Всё, что настоящий снимок получает снаружи.
pub struct StillRuntimeDeps {
    pub store: Arc<dyn MediaStoreService>,
    pub heif: Arc<dyn HeifEncoderService>,
    pub jpeg: Arc<dyn JpegCompressor>,
    pub formats: Arc<dyn StillFileFormats>,
    pub clock: Arc<dyn WallClock>,
    /// Часы приложения: сроки службы снимков и моменты фаз. Настенная дата снимка — отдельно (`clock`).
    pub time: SharedTimeSource,
    pub cameras: Arc<dyn CameraCatalog>,
    /// Шов к потоку рендера (команды снимка и цель основной картинки).
    pub render: Arc<dyn StillRenderPort>,
    pub shutter_sound: Arc<dyn ShutterSoundService>,
    pub orphan_sweep: Arc<dyn OrphanSweepSource>,
    /// Камера для вспышки (14d): совет для Auto и команда снимка со вспышкой.
    pub flash_camera: Arc<dyn FlashCameraPort>,
    /// Мост итогов вспышки от камеры к рендеру; движок камеры держит его как наблюдателя, а запуск службы
    /// подключает к нему поток рендера (поздняя привязка).
    pub flash_relay: Arc<FlashStillRelay>,
    /// Ячейка настроек плана (сессия 16): владелец настроек пишет в неё, сервис снимка читает на каждом нажатии.
    pub plan_settings: StillPlanSettingsSource,
}

/// Собранный снимок: владелец службы и набор для экрана.
pub struct StillRuntime {
    service: StillService,
    backend: CaptureBackend,
}

impl StillRuntime {
    /// Проверяет конфиг службы и запускает её рабочий поток.
    pub fn start(config: &PhotoConfig, deps: StillRuntimeDeps) -> Result<Self, StillServiceStartError> {
        let completion_slot = Arc::new(CaptureCompletionSlot::default());
        let ledger = Arc::new(StillScreenLedger::new(
            Arc::clone(&completion_slot),
            config.ledger_capacity(),
            Arc::clone(&deps.time),
        ));
        let service = StillService::start(
            config.service.clone(),
            StillServiceDeps {
                store: deps.store,
                heif: deps.heif,
                jpeg: deps.jpeg,
                formats: deps.formats,
                clock: deps.clock,
                time: deps.time,
                cameras: deps.cameras,
                phases: Arc::clone(&ledger) as Arc<dyn photo_output::service::StillPhaseSink>,
                targets: Arc::new(RenderTargetRoute::new(Arc::clone(&deps.render))),
            },
        )?;
        let handle = service.handle();
        // С этого момента срыв вспышки от камеры доходит до рендера. Снимок без запущенной службы невозможен,
        // поэтому до привязки итогов вспышки не бывает.
        deps.flash_relay.bind_render(Arc::clone(&deps.render));
        let events = Arc::new(DevelopEventForwarder::new(
            handle.clone(),
            Arc::clone(&ledger) as Arc<dyn StillThumbnailSink>,
        ));
        let capture = Arc::new(StillCaptureService::new(StillCaptureParts {
            service: handle.clone(),
            render: deps.render,
            ledger: Arc::clone(&ledger),
            events: Arc::clone(&events),
            flash_camera: deps.flash_camera,
            plan_settings: deps.plan_settings,
            journal_capacity: config.journal_capacity,
        }));
        let monitor = Arc::new(RealMonitor {
            handle,
            capture: Arc::clone(&capture),
            events,
            ledger,
            orphan_sweep: deps.orphan_sweep,
            flash_relay: deps.flash_relay,
        });
        let backend = CaptureBackend::real(RealBackendParts {
            service: capture as Arc<dyn CaptureService>,
            completion_slot,
            shutter_sound: deps.shutter_sound,
            monitor,
        });
        Ok(Self { service, backend })
    }

    /// Счётчики службы записи.
    pub fn stats(&self) -> StillServiceStats {
        self.service.stats()
    }

    /// Раздаёт части: службу (её держит процессная обвязка) и набор для экрана.
    pub fn into_parts(self) -> (StillService, CaptureBackend) {
        (self.service, self.backend)
    }
}

/// Что получает процессная обвязка: службу (её `Drop` останавливает рабочий поток, поэтому её держит процесс)
/// и набор для экрана.
pub struct StillAssembly {
    /// Служба записи; `None` — работает фейк (причина в диагностике набора).
    pub service: Option<StillService>,
    pub capture: CaptureWiring,
    /// Ячейка настроек плана снимка: ТА ЖЕ, что читает сервис снимка на каждом нажатии. Владелец настроек пишет в неё
    /// ([`StillPlanSettingsSource::replace`]); при запасном фейке читателя нет, запись безвредна.
    pub plan_settings: StillPlanSettingsSource,
}

/// Поднимает настоящий снимок или, если не получилось, ЯВНЫЙ запасной фейк.
///
/// `prerequisites` — результат сбора зависимостей composition root: `Err(причина)` значит «нет рендера, камеры
/// или паспорта телефона». Запуск службы с неверным конфигом или без потока — тоже запасной фейк. Во всех случаях
/// причина попадает в лог и диагностику набора ([`CaptureMode::FakeFallback`]), а не теряется.
pub fn start_still_or_fallback(
    photo: &PhotoConfig,
    screen: &CameraScreenConfig,
    prerequisites: Result<StillRuntimeDeps, String>,
) -> StillAssembly {
    let deps = match prerequisites {
        Ok(deps) => deps,
        Err(reason) => return fallback(screen, reason, StillPlanSettingsSource::default()),
    };
    let plan_settings = deps.plan_settings.clone();
    match StillRuntime::start(photo, deps) {
        Ok(runtime) => {
            let (service, backend) = runtime.into_parts();
            StillAssembly {
                service: Some(service),
                capture: CaptureWiring::Backend(backend),
                plan_settings,
            }
        }
        Err(error) => fallback(screen, format!("служба снимков не запустилась: {error}"), plan_settings),
    }
}

fn fallback(screen: &CameraScreenConfig, reason: String, plan_settings: StillPlanSettingsSource) -> StillAssembly {
    StillAssembly {
        service: None,
        capture: CaptureWiring::Backend(CaptureBackend::fake_fallback(screen, reason)),
        plan_settings,
    }
}

/// Монитор настоящего режима.
struct RealMonitor {
    handle: StillServiceHandle,
    capture: Arc<StillCaptureService>,
    events: Arc<DevelopEventForwarder>,
    ledger: Arc<StillScreenLedger>,
    orphan_sweep: Arc<dyn OrphanSweepSource>,
    flash_relay: Arc<FlashStillRelay>,
}

impl CaptureMonitor for RealMonitor {
    fn diagnostics(&self) -> CaptureDiagnostics {
        CaptureDiagnostics {
            mode: CaptureMode::Real,
            fake: None,
            real: Some(RealDiagnostics {
                service: self.handle.stats(),
                capture: self.capture.counters(),
                events: self.events.counters(),
                screen: self.ledger.counters(),
                orphan_drafts: self.orphan_sweep.orphan_sweep_report(),
                flash: self.flash_relay.counters(),
            }),
        }
    }

    fn journal(&self) -> Vec<camera_screen::shutter::ShotRequest> {
        self.capture.journal()
    }

    fn accepted_total(&self) -> u64 {
        self.capture.counters().accepted
    }

    fn phases_after(&self, cursor: PhaseCursor) -> PhaseBatch {
        self.ledger.phase_log().entries_after(cursor)
    }

    fn phase_cursor_now(&self) -> PhaseCursor {
        self.ledger.phase_log().cursor_now()
    }

    fn frame_choices(&self) -> Vec<ChoiceEntry> {
        self.events.choice_log().snapshot()
    }

    fn flash_routes(&self) -> Vec<FlashRouteEntry> {
        self.capture.flash_routes()
    }

    fn flash_reports(&self) -> Vec<FlashStillReport> {
        self.flash_relay.reports()
    }
}
