//! Вторичная активная камера в движке для режима `Dual-Cam` (`VD17`).
//!
//! # Кто чем владеет
//! * [`DualCamEngine`] — желаемый режим (`Off` / `Active`), состояние открытого вторичного
//!   устройства/сессии (`cam1` фронталка) и счётчик открытий;
//! * `sync` — доведение вторичной камеры до желаемого режима (`open → configure → request`)
//!   с принудительным отключением тёплых ячеек (`66 + 33 + 33 = 132 > 100` на `CPH2447`);
//! * `events` — реакция на события вторичного устройства и сессии (`DeviceDisconnected`,
//!   `DeviceError`, `SessionClosed`, `SecondaryStreaming`).
//!
//! # Инварианты
//! 1. При холодной смене задней камеры (`0.6× ↔ 1×`) закрывается только основная камера;
//!    вторичная продолжает безостановочно стримить (`open_count` не растёт).
//! 2. Любой сбой вторичной камеры переводит в `Failed` только блок `dual_cam` и не роняет основную.
//! 3. При активном `Dual-Cam` тёплые соседние камеры (`StandbyEngine`) принудительно закрыты.

mod events;
mod sync;

use camera_contract::dual_cam::{DualCamCommandRequest, DualCamEngineStatus, DualCamPhase};
use camera_contract::ids::CameraId;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::ConfiguredStream;

use super::{LiveSession, OpenDevice};
use crate::backend::SessionGeneration;
use crate::request_controls::RequestControls;
use camera_contract::control::CaptureIntent;

/// Внутренняя сессия вторичной камеры.
pub(super) struct SecondarySession {
    pub(super) live: LiveSession,
    pub(super) streaming_announced: bool,
}

impl SecondarySession {
    pub(super) fn new(generation: SessionGeneration, configured: ConfiguredStream) -> Self {
        Self {
            live: LiveSession::new(generation, configured),
            streaming_announced: false,
        }
    }

    pub(super) fn has_repeating(&self) -> bool {
        self.live.repeating.is_some()
    }

    /// Бэкенд принял запрос вторичной камеры под этим номером (FR40).
    pub(super) fn set_repeating(&mut self, intent: CaptureIntent, controls: RequestControls, ticket: RequestTicket) {
        self.live.accept_repeating(
            super::RepeatingRequest {
                intent,
                controls,
                flicker: camera_contract::three_a::FlickerProtectionSetting::Off,
            },
            ticket,
        );
    }
}

/// Состояние одновременной фронтальной камеры в [`super::CameraEngine`].
pub(super) struct DualCamEngine {
    desired: DualCamCommandRequest,
    phase: DualCamPhase,
    device: Option<OpenDevice>,
    session: Option<SecondarySession>,
    last_camera: Option<CameraId>,
    failure_reason: Option<String>,
    open_count: u64,
}

impl DualCamEngine {
    /// Номер запроса вторичной камеры, который бэкенд принял и который ещё в силе (для журнала).
    pub(super) fn standing_ticket(&self) -> Option<RequestTicket> {
        self.session.as_ref()?.live.standing_ticket()
    }

    pub(super) fn new() -> Self {
        Self {
            desired: DualCamCommandRequest::Off,
            phase: DualCamPhase::Inactive,
            device: None,
            session: None,
            last_camera: None,
            failure_reason: None,
            open_count: 0,
        }
    }

    pub(super) fn is_requested(&self) -> bool {
        self.desired.is_active()
    }

    pub(super) fn desired(&self) -> DualCamCommandRequest {
        self.desired
    }

    pub(super) fn set_desired(&mut self, request: DualCamCommandRequest) -> bool {
        if self.desired == request {
            return false;
        }
        self.desired = request;
        if !request.is_active() {
            self.failure_reason = None;
            if !self.holds_resources() {
                self.phase = DualCamPhase::Inactive;
            }
        } else if self.phase == DualCamPhase::Failed {
            // Новый явный запрос сбрасывает прежний отказ и пробует поднять вторичную заново.
            self.failure_reason = None;
            self.phase = DualCamPhase::Inactive;
        }
        true
    }

    pub(super) fn holds_resources(&self) -> bool {
        self.device.is_some() || self.session.is_some()
    }

    pub(super) fn clear_resources(&mut self) {
        self.session = None;
        self.device = None;
        if self.phase != DualCamPhase::Failed {
            self.phase = DualCamPhase::Inactive;
        }
    }

    pub(super) fn status(&self) -> DualCamEngineStatus {
        DualCamEngineStatus {
            requested: self.desired.is_active(),
            phase: self.phase,
            camera: self
                .device
                .as_ref()
                .map(|device| device.camera.clone())
                .or_else(|| self.last_camera.clone()),
            configured_size: self
                .session
                .as_ref()
                .map(|session| session.live.configured.stream.buffer_size),
            max_fps: self
                .session
                .as_ref()
                .map(|session| session.live.configured.stream.frame_rate.frames_per_second()),
            failure_reason: self.failure_reason.clone(),
            open_count: self.open_count,
        }
    }
}
