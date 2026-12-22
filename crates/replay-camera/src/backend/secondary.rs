//! Вторая камера: своя сессия на своём потоке кадров, независимая позиция.

use std::sync::{Arc, Mutex};

use camera_contract::control::CaptureIntent;
use camera_contract::ids::CameraId;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ConfiguredStream, FrameRateMechanism, ResolvedStream};
use camera_core::backend::{ConfigureFailure, DeviceGeneration, OpenFailure, RequestFailure, SessionGeneration};
use camera_core::backend_secondary::SecondaryCamera;
use camera_core::request_controls::RequestControls;
use camera_source::EndOfMaterial;
use scene_inputs::SceneStream;

use super::{ReplayCameraBackend, configure_failure};
use crate::device::CameraBinding;
use crate::journal::StreamRole;
use crate::playback::director::{Director, Opening};
use crate::playback::playlist::Playlist;
use crate::playback::session::{FeedSource, Session, SessionStart};
use crate::playback::transport::lock_director;

impl ReplayCameraBackend {
    /// Источник второй камеры: только её кадры и своя позиция. Снятая одновременно с основной (одна сцена, поток
    /// второй камеры) идёт за основной по времени и сама не повторяется.
    fn secondary_source(&self, binding: &CameraBinding) -> Arc<FeedSource> {
        let stream = if binding.runs(SceneStream::Secondary).next().is_some() {
            SceneStream::Secondary
        } else {
            SceneStream::Main
        };
        let beside_primary = stream == SceneStream::Secondary
            && self.primary.as_ref().is_some_and(|primary| {
                Arc::ptr_eq(&primary.source.material, &binding.material) && primary.source.stream == SceneStream::Main
            });
        let at_end = if beside_primary {
            EndOfMaterial::HoldLastFrame
        } else {
            self.stage.transport.at_end()
        };
        let playlist = Arc::new(Playlist::of_camera(&binding.material, stream, &binding.source_camera));
        let director = Arc::new(Mutex::new(Director::new(playlist, at_end)));
        self.stage
            .transport
            .limit_to_segment(&director, &binding.material, stream);
        if !beside_primary {
            // Своя запись — свой конец и своё «сначала»: команды панели действуют и на неё.
            self.stage.transport.register_independent(&director);
        }
        Arc::new(FeedSource {
            material: Arc::clone(&binding.material),
            stream,
            director,
        })
    }
}

impl SecondaryCamera for ReplayCameraBackend {
    fn open_secondary_device(&mut self, camera: &CameraId, generation: DeviceGeneration) -> Result<(), OpenFailure> {
        self.close_secondary();
        self.requested_binding(camera)?;
        self.secondary_generation = generation;
        self.secondary_camera = Some(camera.clone());
        Ok(())
    }

    fn configure_secondary_session(
        &mut self,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure> {
        let camera = self
            .secondary_camera
            .clone()
            .ok_or(ConfigureFailure::DeviceDisconnected)?;
        let binding = self
            .binding(&camera)
            .map_err(|_| ConfigureFailure::DeviceDisconnected)?;
        self.secondary = None;
        let source = self.secondary_source(&binding);
        let opening = lock_director(&source.director).open_camera(&binding.source_camera);
        let Opening::At(index) = opening else {
            return Err(configure_failure("в сцене нет кадров этой камеры"));
        };
        let session = Session::start(
            &self.stage,
            SessionStart {
                role: StreamRole::Secondary,
                camera,
                generation,
                producer: self.secondary_producer.clone(),
                source,
                index,
                source_camera: binding.source_camera.clone(),
                device: self.secondary_generation,
                stream: stream.clone(),
            },
        )
        .map_err(|error| configure_failure(&error.to_string()))?;
        let mechanism = session
            .source
            .run_of_shot(index)
            .map_or(FrameRateMechanism::HalDefault, |run| run.passport.frame_rate_mechanism);
        self.secondary = Some(session);
        Ok(ConfiguredStream {
            stream: stream.clone(),
            frame_rate_mechanism: mechanism,
        })
    }

    fn set_secondary_repeating_request(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure> {
        let Some(session) = &self.secondary else {
            return Err(RequestFailure::NoSession);
        };
        self.journal_request(StreamRole::Secondary, session, intent, controls, ticket);
        if !session.control.orders().requesting {
            session.producer.note_repeating_request_resumed(session.epoch());
            session.control.change(|orders| {
                orders.requesting = true;
                orders.resumes += 1;
            });
        }
        Ok(())
    }

    fn close_secondary(&mut self) {
        self.secondary = None;
        self.secondary_camera = None;
    }
}
