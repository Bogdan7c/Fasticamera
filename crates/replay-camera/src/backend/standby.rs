//! Тёплая камера: своя сессия, один кадр «поток идёт», обмен ролей без остановки потоков.

use std::sync::Arc;

use camera_contract::control::CaptureIntent;
use camera_contract::ids::CameraId;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ConfiguredStream, FrameRateMechanism, ResolvedStream};
use camera_core::backend::{ConfigureFailure, DeviceGeneration, OpenFailure, RequestFailure, SessionGeneration};
use camera_core::backend_standby::{StandbyCamera, StandbySlotId, StandbySwapFailure};
use camera_core::request_controls::RequestControls;
use raw_frame_stream::StandbyPromotion;

use super::{ReplayCameraBackend, configure_failure};
use crate::journal::StreamRole;
use crate::playback::director::Opening;
use crate::playback::session::{Session, SessionStart};
use crate::playback::transport::lock_director;

/// Ячейка тёплой камеры.
#[derive(Default)]
pub(super) struct StandbyCell {
    camera: Option<CameraId>,
    device: Option<DeviceGeneration>,
    session: Option<Session>,
}

impl ReplayCameraBackend {
    fn cell(&mut self, slot: StandbySlotId) -> Result<&mut StandbyCell, ConfigureFailure> {
        self.standby
            .get_mut(slot.index())
            .ok_or_else(|| configure_failure("такой тёплой ячейки нет"))
    }
}

impl StandbyCamera for ReplayCameraBackend {
    fn capacity(&self) -> usize {
        self.standby.len()
    }

    fn open_standby_device(
        &mut self,
        slot: StandbySlotId,
        camera: &CameraId,
        generation: DeviceGeneration,
    ) -> Result<(), OpenFailure> {
        self.close_standby(slot);
        self.binding(camera)?;
        if let Some(cell) = self.standby.get_mut(slot.index()) {
            cell.camera = Some(camera.clone());
            cell.device = Some(generation);
        }
        Ok(())
    }

    fn configure_standby_session(
        &mut self,
        slot: StandbySlotId,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure> {
        let cell = self.cell(slot)?;
        let (Some(camera), Some(device)) = (cell.camera.clone(), cell.device) else {
            return Err(ConfigureFailure::DeviceDisconnected);
        };
        let binding = self
            .binding(&camera)
            .map_err(|_| ConfigureFailure::DeviceDisconnected)?;
        let source = self.primary_source(&binding);
        // Позицию тёплая не двигает: играет основная.
        let opening = lock_director(&source.director).would_open(&binding.source_camera);
        let Opening::At(index) = opening else {
            return Err(configure_failure("в сцене нет кадров этой камеры"));
        };
        let session = Session::start(
            &self.stage,
            SessionStart {
                role: StreamRole::Standby,
                camera,
                generation,
                producer: self.producer.clone(),
                source,
                index,
                source_camera: binding.source_camera.clone(),
                device,
                stream: stream.clone(),
            },
        )
        .map_err(|error| configure_failure(&error.to_string()))?;
        let mechanism = session
            .source
            .run_of_shot(index)
            .map_or(FrameRateMechanism::HalDefault, |run| run.passport.frame_rate_mechanism);
        self.cell(slot)?.session = Some(session);
        Ok(ConfiguredStream {
            stream: stream.clone(),
            frame_rate_mechanism: mechanism,
        })
    }

    fn set_standby_repeating_request(
        &mut self,
        slot: StandbySlotId,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure> {
        if let Some(session) = self
            .standby
            .get_mut(slot.index())
            .and_then(|cell| cell.session.as_mut())
        {
            session.asked_controls = Some(*controls);
        }
        let Some(session) = self.standby.get(slot.index()).and_then(|cell| cell.session.as_ref()) else {
            return Err(RequestFailure::NoSession);
        };
        // Тёплую на экране не видно: пометки не ставятся, запрос виден в журнале.
        self.journal_request(StreamRole::Standby, session, intent, controls, ticket);
        session.control.change(|orders| orders.requesting = true);
        Ok(())
    }

    fn close_standby(&mut self, slot: StandbySlotId) {
        if let Some(cell) = self.standby.get_mut(slot.index()) {
            *cell = StandbyCell::default();
        }
    }

    fn swap_standby_with_primary(&mut self, slot: StandbySlotId) -> Result<(), StandbySwapFailure> {
        let Some(warm) = self
            .standby
            .get(slot.index())
            .and_then(|cell| cell.session.as_ref())
            .filter(|session| session.control.orders().requesting)
        else {
            return Err(StandbySwapFailure::StandbyNotStreaming);
        };
        let Some(primary) = self
            .primary
            .as_ref()
            .filter(|session| session.control.orders().requesting)
        else {
            return Err(StandbySwapFailure::PrimaryNotStreaming);
        };
        let camera = warm.camera.clone();
        let Ok(binding) = self.binding(&camera) else {
            return Err(StandbySwapFailure::StandbyNotStreaming);
        };
        let director = Arc::clone(&warm.source.director);
        let previous = Arc::clone(&primary.source.director);
        {
            // Замки позиций держатся на время обмена: потоки подачи не отдадут кадр в старой роли посреди него.
            let mut warm_director = lock_director(&director);
            let _previous_director = (!Arc::ptr_eq(&director, &previous)).then(|| lock_director(&previous));
            if !matches!(
                warm.producer.promote_standby(warm.epoch()),
                StandbyPromotion::Promoted { .. }
            ) {
                return Err(StandbySwapFailure::StandbyNotStreaming);
            }
            warm_director.open_camera(&binding.source_camera);
            primary.control.change(|orders| orders.role = StreamRole::Standby);
            warm.control.change(|orders| {
                orders.role = StreamRole::Primary;
                orders.resumes += 1;
            });
        }
        self.stage.transport.activate(&director);
        self.open = Some(camera.clone());
        self.primary_flushed = false;
        if let Some(cell) = self.standby.get_mut(slot.index()) {
            cell.camera = self.primary.as_ref().map(|session| session.camera.clone());
            std::mem::swap(&mut self.primary, &mut cell.session);
            if let Some(previous) = cell.device.replace(self.device_generation) {
                self.device_generation = previous;
            }
        }
        // Пометки теперь о новой камере: прежние сняты, её режим и запрос сверяются с тем, что она играет.
        self.note_shown(&camera);
        if let Some(session) = &self.primary {
            self.check_session(session);
        }
        Ok(())
    }
}
