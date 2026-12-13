//! Вторичная камера fake-бэкенда для тестов `Dual-Cam` (`VD17`).

use std::collections::VecDeque;

use camera_contract::control::CaptureIntent;
use camera_contract::ids::CameraId;
use camera_contract::stream::{ConfiguredStream, FrameRateMechanism, ResolvedStream};

use super::repeating::FakeRepeating;
use super::{BackendCall, BackendMethod, FakeBackendControl, FakeCameraBackend, FakeEventDelivery};
use crate::backend::{
    BackendEvent, ConfigureFailure, DeviceErrorKind, DeviceGeneration, OpenFailure, RequestFailure, SessionGeneration,
};
use crate::backend_secondary::{SecondaryCamera, SecondarySupport};
use crate::request_controls::RequestControls;
use camera_contract::request_ticket::RequestTicket;

pub(super) struct FakeSecondaryState {
    pub(super) supported: bool,
    pub(super) device: Option<(CameraId, DeviceGeneration)>,
    pub(super) session: Option<(ResolvedStream, SessionGeneration)>,
    pub(super) repeating: Option<FakeRepeating>,
    pub(super) streaming_announced: bool,
    pub(super) open_script: VecDeque<Result<(), OpenFailure>>,
    pub(super) configure_script: VecDeque<Result<(), ConfigureFailure>>,
    pub(super) request_script: VecDeque<Result<(), RequestFailure>>,
}

impl FakeSecondaryState {
    pub(super) fn new() -> Self {
        Self {
            supported: true,
            device: None,
            session: None,
            repeating: None,
            streaming_announced: false,
            open_script: VecDeque::new(),
            configure_script: VecDeque::new(),
            request_script: VecDeque::new(),
        }
    }
}

impl FakeBackendControl {
    /// Включить или отключить поддержку вторичной камеры на fake-бэкенде.
    pub fn set_secondary_supported(&self, supported: bool) {
        self.lock().secondary.supported = supported;
    }

    pub fn push_secondary_open_result(&self, result: Result<(), OpenFailure>) {
        self.lock().secondary.open_script.push_back(result);
    }

    pub fn push_secondary_configure_result(&self, result: Result<(), ConfigureFailure>) {
        self.lock().secondary.configure_script.push_back(result);
    }

    pub fn push_secondary_request_result(&self, result: Result<(), RequestFailure>) {
        self.lock().secondary.request_script.push_back(result);
    }

    pub fn secondary_camera(&self) -> Option<CameraId> {
        self.lock().secondary.device.as_ref().map(|(camera, _)| camera.clone())
    }

    pub fn secondary_stream(&self) -> Option<ResolvedStream> {
        self.lock().secondary.session.as_ref().map(|(stream, _)| stream.clone())
    }

    pub fn secondary_repeating_request(&self) -> Option<(CaptureIntent, RequestControls)> {
        self.lock().secondary.repeating.map(FakeRepeating::parameters)
    }

    /// Номер последнего запроса вторичной камеры (FR40).
    pub fn secondary_repeating_ticket(&self) -> Option<RequestTicket> {
        self.lock().secondary.repeating.map(|repeating| repeating.ticket)
    }

    pub fn disconnect_secondary_device(&self) -> FakeEventDelivery {
        let device = self.lock().secondary.device.as_ref().map(|(_, gen_)| *gen_);
        let Some(device) = device else {
            return FakeEventDelivery::NothingToAttachTo;
        };
        self.lock().secondary.device = None;
        self.lock().secondary.session = None;
        self.lock().secondary.repeating = None;
        self.send_event(BackendEvent::DeviceDisconnected { device })
    }

    pub fn fail_secondary_device(&self, error: DeviceErrorKind) -> FakeEventDelivery {
        let device = self.lock().secondary.device.as_ref().map(|(_, gen_)| *gen_);
        let Some(device) = device else {
            return FakeEventDelivery::NothingToAttachTo;
        };
        self.send_event(BackendEvent::DeviceError { device, error })
    }

    pub fn close_secondary_session_unexpectedly(&self) -> FakeEventDelivery {
        let session = self.lock().secondary.session.as_ref().map(|(_, gen_)| *gen_);
        let Some(session) = session else {
            return FakeEventDelivery::NothingToAttachTo;
        };
        self.lock().secondary.session = None;
        self.lock().secondary.repeating = None;
        self.send_event(BackendEvent::SessionClosed { session })
    }

    pub fn complete_secondary_frames(&self) -> FakeEventDelivery {
        let session = {
            let mut state = self.lock();
            let Some((_, session)) = state.secondary.session else {
                return FakeEventDelivery::NothingToAttachTo;
            };
            if state.secondary.repeating.is_none() {
                return FakeEventDelivery::NothingToAttachTo;
            }
            if std::mem::replace(&mut state.secondary.streaming_announced, true) {
                return FakeEventDelivery::Sent;
            }
            session
        };
        self.send_event(BackendEvent::SecondaryStreaming { session })
    }
}

impl FakeCameraBackend {
    pub(super) fn secondary_support(&mut self) -> SecondarySupport<'_> {
        if self.control.lock().secondary.supported {
            SecondarySupport::Available(self)
        } else {
            SecondarySupport::Unsupported
        }
    }
}

impl SecondaryCamera for FakeCameraBackend {
    fn open_secondary_device(&mut self, camera: &CameraId, generation: DeviceGeneration) -> Result<(), OpenFailure> {
        self.enter(
            BackendMethod::OpenSecondaryDevice,
            BackendCall::OpenSecondaryDevice {
                camera: camera.clone(),
                generation,
            },
        );
        let mut state = self.control.lock();
        if let Some(Err(err)) = state.secondary.open_script.pop_front() {
            return Err(err);
        }
        state.secondary.device = Some((camera.clone(), generation));
        state.secondary.session = None;
        state.secondary.repeating = None;
        state.secondary.streaming_announced = false;
        Ok(())
    }

    fn configure_secondary_session(
        &mut self,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure> {
        self.enter(
            BackendMethod::ConfigureSecondarySession,
            BackendCall::ConfigureSecondarySession {
                stream: stream.clone(),
                generation,
            },
        );
        let mut state = self.control.lock();
        if state.secondary.device.is_none() {
            return Err(ConfigureFailure::DeviceDisconnected);
        }
        if let Some(Err(err)) = state.secondary.configure_script.pop_front() {
            return Err(err);
        }
        state.secondary.session = Some((stream.clone(), generation));
        state.secondary.repeating = None;
        state.secondary.streaming_announced = false;
        Ok(ConfiguredStream {
            stream: stream.clone(),
            frame_rate_mechanism: FrameRateMechanism::HalDefault,
        })
    }

    fn set_secondary_repeating_request(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure> {
        self.enter(
            BackendMethod::SetSecondaryRepeatingRequest,
            BackendCall::SetSecondaryRepeatingRequest {
                intent,
                controls: *controls,
            },
        );
        let mut state = self.control.lock();
        if state.secondary.session.is_none() {
            return Err(RequestFailure::NoSession);
        }
        if let Some(Err(err)) = state.secondary.request_script.pop_front() {
            return Err(err);
        }
        state.secondary.repeating = Some(FakeRepeating::new(intent, controls, ticket));
        Ok(())
    }

    fn close_secondary(&mut self) {
        self.enter(BackendMethod::CloseSecondary, BackendCall::CloseSecondary);
        let mut state = self.control.lock();
        state.secondary.device = None;
        state.secondary.session = None;
        state.secondary.repeating = None;
        state.secondary.streaming_announced = false;
    }
}
