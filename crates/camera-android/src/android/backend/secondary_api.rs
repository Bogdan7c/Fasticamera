//! `SecondaryCamera` для `AndroidCameraBackend` (`Dual-Cam`, `VD17`).
//!
//! Вторичная камера (фронтальная `1` на `CPH2447`) открывается в отдельной линии [`StandbyLine`],
//! использует собственный [`RawFrameProducer`] (отдельный `RawFrameStream` для фронталки) и
//! вспомогательный 3A-поток для автономного вендорского AE/AWB. Закрытие основной камеры при
//! холодной смене `0.6× ↔ 1×` вторичную линию не затрагивает.

use camera_contract::control::CaptureIntent;
use camera_contract::ids::CameraId;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ConfiguredStream, ResolvedStream};
use camera_core::backend::{ConfigureFailure, DeviceGeneration, OpenFailure, RequestFailure, SessionGeneration};
use camera_core::backend_secondary::{SecondaryCamera, SecondarySupport};
use camera_core::request_controls::RequestControls;

use super::session_build::{RequestEnv, SessionEnv, apply_repeating_request, build_session};
use super::{AndroidCameraBackend, LOG_TARGET};
use crate::android::device::OpenedDevice;
use crate::result_routing::CaptureRole;

impl AndroidCameraBackend {
    /// Поддержка одновременной вторичной камеры: есть, когда подключён `secondary_producer`.
    pub(super) fn secondary_support(&mut self) -> SecondarySupport<'_> {
        if self.secondary_producer.is_some() {
            SecondarySupport::Available(self)
        } else {
            SecondarySupport::Unsupported
        }
    }

    /// Закрывает вторичную камеру (остановка бэкенда / команда `close_secondary`).
    pub(super) fn close_secondary_line(&mut self) {
        self.secondary.close();
    }
}

impl SecondaryCamera for AndroidCameraBackend {
    fn open_secondary_device(&mut self, camera: &CameraId, generation: DeviceGeneration) -> Result<(), OpenFailure> {
        self.reap_retired_readers();
        self.secondary.close();
        match OpenedDevice::open(
            &self.manager,
            camera,
            generation,
            self.events.clone(),
            std::sync::Arc::clone(&self.diagnostics),
        ) {
            Ok(device) => {
                self.secondary.device = Some(device);
                Ok(())
            }
            Err(failure) => {
                if let OpenFailure::Backend(backend) = &failure {
                    self.note_failure(backend);
                }
                tracing::warn!(target: LOG_TARGET, camera = %camera, %failure, "вторичная камера Dual-Cam не открылась");
                Err(failure)
            }
        }
    }

    fn configure_secondary_session(
        &mut self,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure> {
        self.reap_retired_readers();
        let Some(secondary_producer) = self.secondary_producer.as_ref() else {
            return Err(ConfigureFailure::DeviceDisconnected);
        };
        let Some(device) = self.secondary.device.as_mut() else {
            return Err(ConfigureFailure::DeviceDisconnected);
        };
        if let Some(previous) = self.secondary.session.take() {
            self.secondary.parked_outputs = Some(previous.into_parked_outputs());
        }
        let env = SessionEnv {
            config: &self.config,
            lens_shading: &self.lens_shading,
            catalog: &self.catalog,
            events: &self.events,
            diagnostics: &self.diagnostics,
            producer: secondary_producer,
            cpu_probe: &self.cpu_probe,
            retired_readers: &self.retired_readers,
            full_result_copy: &self.full_result_copy,
            time: &self.time,
        };
        match build_session(&env, device, stream, generation, CaptureRole::Secondary) {
            Ok(built) => {
                self.diagnostics.record_retained_session_context();
                self.retained_state_contexts.push(built.state_context);
                self.secondary.session = Some(built.session);
                Ok(built.configured)
            }
            Err(failure) => {
                self.diagnostics
                    .record_failure("configure_secondary_session", 0, &failure.to_string());
                Err(failure)
            }
        }
    }

    fn set_secondary_repeating_request(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure> {
        self.reap_retired_readers();
        let (Some(device), Some(session)) = (self.secondary.device.as_ref(), self.secondary.session.as_mut()) else {
            return Err(RequestFailure::NoSession);
        };
        let env = RequestEnv {
            flicker: self.flicker,
            catalog: &self.catalog,
            diagnostics: &self.diagnostics,
        };
        apply_repeating_request(&env, device, session, intent, controls, ticket)
    }

    fn close_secondary(&mut self) {
        self.reap_retired_readers();
        if self.secondary.is_open() {
            tracing::debug!(target: LOG_TARGET, "закрытие вторичной камеры Dual-Cam");
        }
        self.secondary.close();
        self.reap_retired_readers();
    }
}
