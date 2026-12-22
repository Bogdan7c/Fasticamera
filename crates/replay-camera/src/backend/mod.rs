//! `ReplayCameraBackend` — камера симулятора за контрактом [`CameraBackend`]: каталог из виртуального устройства,
//! сессии как потоки подачи, сверка запросов и честные отказы на то, чего в сцене нет.
//!
//! Правило отказов: `Err` из повторяющегося запроса движок считает аварией сессии, поэтому «не исполнено» там — только
//! `Ok` с пометкой. Разовые просьбы (тап, серия, вспышка) получают `Err` сразу — движок не ждёт срока.

mod requests;
mod secondary;
mod standby;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use camera_contract::availability::CameraUnavailableReason;
use camera_contract::capabilities::CameraDescriptor;
use camera_contract::capture_result::CaptureResultMeta;
use camera_contract::control::CaptureIntent;
use camera_contract::flash::FlashShotId;
use camera_contract::frame_passport::StreamPassport;
use camera_contract::ids::CameraId;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ConfiguredStream, FrameRateMechanism, ResolvedStream};
use camera_contract::three_a::{BurstId, ExposureBracket, PointRequestId};
use camera_core::backend::{
    BackendFailure, CameraBackend, ConfigureFailure, DeviceGeneration, FlashStillSupport, OpenFailure, RequestFailure,
    SessionGeneration,
};
use camera_core::backend_secondary::SecondarySupport;
use camera_core::backend_standby::StandbySupport;
use camera_core::request_controls::{AfTrigger, RequestControls};
use camera_source::{NoticeKind, PlaybackState};
use raw_frame_stream::RawFrameProducer;
use scene_inputs::SceneStream;

use self::requests::{Check, control_checks, stream_checks};
use self::standby::StandbyCell;
use crate::device::{CameraBinding, VirtualDevice};
use crate::journal::{OneShotKind, OneShotOutcome, Record, RecordedValues, RequestField, StreamRole};
use crate::playback::director::{Director, Opening};
use crate::playback::playlist::Playlist;
use crate::playback::session::{FeedSource, Session, SessionStart};
use crate::playback::stage::Stage;
use crate::playback::transport::lock_director;

/// Почему кадров по разовой просьбе нет.
const NO_ONE_SHOT_FRAMES: &str =
    "в сцене нет кадров, снятых по этой просьбе: записано только то, что телефон снял тогда";

pub(crate) struct ReplayCameraBackend {
    // Порядок полей — порядок разрушения: сначала сессии (их потоки останавливаются), потом общие части.
    primary: Option<Session>,
    standby: Vec<StandbyCell>,
    secondary: Option<Session>,
    secondary_camera: Option<CameraId>,
    device: Arc<VirtualDevice>,
    open: Option<CameraId>,
    /// Поколение открытого устройства.
    device_generation: DeviceGeneration,
    /// Поколение открытого устройства второй камеры.
    secondary_generation: DeviceGeneration,
    /// Камера последней настроенной основной сессии: по её смене снимаются пометки прежней.
    shown: Option<CameraId>,
    /// Конвейер основной камеры сброшен (`abort_captures`) и ждёт нового запроса.
    primary_flushed: bool,
    producer: RawFrameProducer,
    secondary_producer: RawFrameProducer,
    /// Позиции основной камеры по сцене и потоку: возврат к камере продолжает с того же места.
    directors: BTreeMap<(usize, SceneStream), Arc<Mutex<Director>>>,
    stage: Arc<Stage>,
}

impl ReplayCameraBackend {
    pub(crate) fn new(
        device: Arc<VirtualDevice>,
        stage: Arc<Stage>,
        producer: RawFrameProducer,
        secondary_producer: RawFrameProducer,
    ) -> Self {
        let standby = std::iter::repeat_with(StandbyCell::default)
            .take(stage.config.standby_capacity)
            .collect();
        Self {
            primary: None,
            standby,
            secondary: None,
            secondary_camera: None,
            device,
            open: None,
            device_generation: DeviceGeneration(0),
            secondary_generation: DeviceGeneration(0),
            shown: None,
            primary_flushed: false,
            producer,
            secondary_producer,
            directors: BTreeMap::new(),
            stage,
        }
    }

    /// Что играет камера; камеры без сцены или без описания на устройстве нет.
    fn binding(&self, camera: &CameraId) -> Result<CameraBinding, OpenFailure> {
        let described = self.device.catalog().iter().any(|descriptor| &descriptor.id == camera);
        match self.device.binding(camera) {
            Some(binding) if described => Ok(binding.clone()),
            _ => Err(OpenFailure::Unavailable {
                reason: CameraUnavailableReason::CameraNotPresent,
            }),
        }
    }

    /// Открытие по просьбе человека: отказ называется пометкой. Тёплые камеры движок открывает сам, о них молчим.
    fn requested_binding(&self, camera: &CameraId) -> Result<CameraBinding, OpenFailure> {
        self.binding(camera).inspect_err(|_| {
            self.stage.notices.raise(
                &format!("camera.{camera}"),
                NoticeKind::Unavailable,
                format!("камеры {camera} нет: ни одна запись для неё не подложена"),
            );
        })
    }

    /// На экране камера `camera`. Если она сменилась, пометки о прежней камере и её просьбах снимаются.
    fn note_shown(&mut self, camera: &CameraId) {
        if self.shown.as_ref().is_some_and(|shown| shown != camera) {
            for prefix in ["camera.", "one_shot.", "request."] {
                self.stage.notices.clear_prefixed(prefix);
            }
        }
        self.shown = Some(camera.clone());
    }

    /// Сверяет с записанным всё, что движок просил у сессии: режим потока и последний запрос.
    fn check_session(&self, session: &Session) {
        let (passport, capture) = recorded_now(session);
        if let Some(passport) = passport {
            self.apply_checks(&stream_checks(&session.asked_stream, &passport));
        }
        if let Some(controls) = &session.asked_controls {
            self.apply_checks(&control_checks(controls, capture.as_ref()));
        }
    }

    /// Источник кадров основной камеры: поток сцены и общая для сцены позиция.
    fn primary_source(&mut self, binding: &CameraBinding) -> Arc<FeedSource> {
        let stream = if binding.runs(SceneStream::Main).next().is_some() {
            SceneStream::Main
        } else {
            SceneStream::Secondary
        };
        let key = (Arc::as_ptr(&binding.material) as usize, stream);
        let transport = &self.stage.transport;
        let director = self.directors.entry(key).or_insert_with(|| {
            let playlist = Arc::new(Playlist::of_stream(&binding.material, stream));
            let director = Arc::new(Mutex::new(Director::new(playlist, transport.at_end())));
            transport.limit_to_segment(&director, &binding.material, stream);
            transport.register(Arc::clone(&director));
            director
        });
        Arc::new(FeedSource {
            material: Arc::clone(&binding.material),
            stream,
            director: Arc::clone(director),
        })
    }

    /// Открыта ли камера и что она играет.
    fn open_binding(&self) -> Result<(CameraId, CameraBinding), ConfigureFailure> {
        let camera = self.open.clone().ok_or(ConfigureFailure::DeviceDisconnected)?;
        let binding = self
            .binding(&camera)
            .map_err(|_| ConfigureFailure::DeviceDisconnected)?;
        Ok((camera, binding))
    }

    /// Пометки по сверке: неисполненное называется, исполнимое снимается.
    fn apply_checks(&self, checks: &[Check]) {
        for check in checks {
            match &check.unmet {
                Some(text) => self
                    .stage
                    .notices
                    .raise(&check.notice_key(), NoticeKind::NotFulfilled, text.clone()),
                None => self.stage.notices.clear(&check.notice_key()),
            }
        }
    }

    /// Строка журнала о запросе: что просили, что не исполнено и что записано у ближайшего кадра.
    fn journal_request(
        &self,
        role: StreamRole,
        session: &Session,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Vec<Check> {
        let (values, checks) = {
            let mut director = lock_director(&session.source.director);
            let position = director.peek();
            let playlist = director.playlist();
            let frame = position
                .and_then(|position| playlist.shots.get(position.index))
                .and_then(|shot| session.source.frame(shot.run, shot.item));
            let capture = frame.and_then(|frame| frame.capture);
            let values = RecordedValues {
                sequence: frame.map(|frame| frame.recorded_sequence.0),
                request_ticket: capture
                    .and_then(|capture| capture.three_a.request_ticket)
                    .map(RequestTicket::get),
                exposure_ns: capture
                    .and_then(|capture| capture.exposure_time)
                    .and_then(|time| u64::try_from(time.as_nanos()).ok()),
                iso: capture.and_then(|capture| capture.sensitivity_iso),
                focus_distance_diopters: capture.and_then(|capture| capture.three_a.focus_distance_diopters),
            };
            (values, control_checks(controls, capture.as_ref()))
        };
        let not_fulfilled: Vec<RequestField> = checks
            .iter()
            .filter_map(|check| {
                check.unmet.clone().map(|text| RequestField {
                    field: check.field,
                    text,
                })
            })
            .collect();
        let asked = serde_json::to_value(controls).unwrap_or_else(|error| {
            tracing::error!(%error, "план запроса не сериализуется для журнала прогона");
            serde_json::Value::Null
        });
        self.stage.journal().record(&Record::Request {
            role,
            engine_ticket: ticket.get(),
            intent: match intent {
                CaptureIntent::Preview => "preview",
                CaptureIntent::VideoRecord => "video_record",
            },
            asked,
            verdict: if not_fulfilled.is_empty() {
                "fulfilled"
            } else {
                "not_fulfilled"
            },
            not_fulfilled,
            recorded: values,
        });
        checks
    }

    /// Отказ разовой просьбе: пометка, строка журнала и ошибка, чтобы движок не ждал срока.
    fn refuse(&self, what: OneShotKind, operation: &'static str, key: &str, text: &str) -> RequestFailure {
        self.note_one_shot(what, OneShotOutcome::Refused);
        self.stage.notices.raise(key, NoticeKind::NotFulfilled, text);
        RequestFailure::Backend(BackendFailure {
            operation,
            code: 0,
            detail: NO_ONE_SHOT_FRAMES.to_owned(),
        })
    }

    fn note_one_shot(&self, what: OneShotKind, outcome: OneShotOutcome) {
        self.stage.journal().record(&Record::OneShot {
            what,
            outcome,
            reason: NO_ONE_SHOT_FRAMES,
        });
    }

    fn note_application_stopped(&self) {
        self.stage.transport.update(|status| {
            if status.state != PlaybackState::NotStarted {
                status.state = PlaybackState::StoppedByApplication;
                status.delivered_fps = 0.0;
            }
        });
    }
}

impl CameraBackend for ReplayCameraBackend {
    fn load_catalog(&mut self) -> Result<Vec<CameraDescriptor>, BackendFailure> {
        Ok(self.device.catalog().to_vec())
    }

    fn open_device(&mut self, camera: &CameraId, generation: DeviceGeneration) -> Result<(), OpenFailure> {
        self.close_device();
        self.requested_binding(camera)?;
        self.device_generation = generation;
        self.open = Some(camera.clone());
        Ok(())
    }

    fn configure_session(
        &mut self,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure> {
        let (camera, binding) = self.open_binding()?;
        // Прежняя сессия останавливается раньше, чем переставляется позиция: её кадры не должны сдвинуть новую.
        self.primary = None;
        self.primary_flushed = false;
        self.stage.set_primary_requested(false);
        let source = self.primary_source(&binding);
        let opening = lock_director(&source.director).open_camera(&binding.source_camera);
        let Opening::At(index) = opening else {
            return Err(configure_failure("в сцене нет кадров этой камеры"));
        };
        self.stage.transport.activate(&source.director);
        let session = Session::start(
            &self.stage,
            SessionStart {
                role: StreamRole::Primary,
                camera,
                generation,
                producer: self.producer.clone(),
                source,
                index,
                source_camera: binding.source_camera.clone(),
                device: self.device_generation,
                stream: stream.clone(),
            },
        )
        .map_err(|error| configure_failure(&error.to_string()))?;
        let shown = session.camera.clone();
        self.note_shown(&shown);
        self.check_session(&session);
        let mechanism = recorded_mechanism(&session);
        self.primary = Some(session);
        Ok(ConfiguredStream {
            // Движок получает ровно то, что просил: иначе он пересоздавал бы сессию без конца.
            stream: stream.clone(),
            frame_rate_mechanism: mechanism,
        })
    }

    fn set_repeating_request(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure> {
        if let Some(session) = &mut self.primary {
            session.asked_controls = Some(*controls);
        }
        let Some(session) = &self.primary else {
            return Err(RequestFailure::NoSession);
        };
        let checks = self.journal_request(StreamRole::Primary, session, intent, controls, ticket);
        let resumes = !session.control.orders().requesting;
        if resumes || self.primary_flushed {
            // Темп опоры потерь начинается заново до первого кадра нового запроса.
            session.producer.note_repeating_request_resumed(session.epoch());
        }
        self.primary_flushed = false;
        self.stage.set_primary_requested(true);
        if resumes {
            session.control.change(|orders| {
                orders.requesting = true;
                orders.resumes += 1;
            });
        }
        self.apply_checks(&checks);
        Ok(())
    }

    fn submit_focus_trigger(
        &mut self,
        _intent: CaptureIntent,
        _controls: &RequestControls,
        trigger: AfTrigger,
        _request: PointRequestId,
    ) -> Result<(), RequestFailure> {
        if self.primary.is_none() {
            return Err(RequestFailure::NoSession);
        }
        match trigger {
            // Отменять нечего: тап и не начинался.
            AfTrigger::Cancel => {
                self.note_one_shot(OneShotKind::FocusCancel, OneShotOutcome::Ignored);
                Ok(())
            }
            AfTrigger::Start => Err(self.refuse(
                OneShotKind::FocusTrigger,
                "submit_focus_trigger",
                "one_shot.focus",
                "не исполнено: тап фокуса — кадров по нему в сцене нет",
            )),
        }
    }

    fn submit_bracket(
        &mut self,
        _intent: CaptureIntent,
        _base: &RequestControls,
        _bracket: &ExposureBracket,
        _burst: BurstId,
    ) -> Result<(), RequestFailure> {
        if self.primary.is_none() {
            return Err(RequestFailure::NoSession);
        }
        Err(self.refuse(
            OneShotKind::Burst,
            "submit_bracket",
            "one_shot.burst",
            "не исполнено: серия — кадров по ней в сцене нет",
        ))
    }

    fn flash_still_support(&mut self) -> FlashStillSupport {
        self.note_one_shot(OneShotKind::FlashStill, OneShotOutcome::Refused);
        self.stage.notices.raise(
            "one_shot.flash",
            NoticeKind::NotFulfilled,
            "не исполнено: вспышка — кадра со вспышкой в сцене нет",
        );
        FlashStillSupport::Refused {
            reason: NO_ONE_SHOT_FRAMES.to_owned(),
        }
    }

    fn submit_flash_still(
        &mut self,
        _intent: CaptureIntent,
        _controls: &RequestControls,
        _shot: FlashShotId,
    ) -> Result<(), RequestFailure> {
        if self.primary.is_none() {
            return Err(RequestFailure::NoSession);
        }
        Err(self.refuse(
            OneShotKind::FlashStill,
            "submit_flash_still",
            "one_shot.flash",
            "не исполнено: вспышка — кадра со вспышкой в сцене нет",
        ))
    }

    fn stop_repeating(&mut self) -> Result<(), RequestFailure> {
        let Some(session) = &self.primary else {
            return Err(RequestFailure::NoSession);
        };
        session.control.change(|orders| orders.requesting = false);
        session.producer.note_repeating_request_stopped(session.epoch());
        self.stage.set_primary_requested(false);
        self.note_application_stopped();
        Ok(())
    }

    fn abort_captures(&mut self) -> Result<(), RequestFailure> {
        let Some(session) = &self.primary else {
            return Err(RequestFailure::NoSession);
        };
        // Очереди запросов у сцены нет: подачу сброс не трогает, меняется только учёт потерь камеры.
        session.producer.note_repeating_request_stopped(session.epoch());
        self.primary_flushed = true;
        Ok(())
    }

    fn close_session(&mut self) {
        if self.primary.take().is_some() {
            self.stage.set_primary_requested(false);
            self.note_application_stopped();
        }
    }

    fn close_device(&mut self) {
        self.close_session();
        self.open = None;
    }

    fn standby(&mut self) -> StandbySupport<'_> {
        StandbySupport::Available(self)
    }

    fn secondary(&mut self) -> SecondarySupport<'_> {
        SecondarySupport::Available(self)
    }
}

/// Паспорт и ответ камеры кадра, который сессия подаст следующим.
fn recorded_now(session: &Session) -> (Option<Arc<StreamPassport>>, Option<CaptureResultMeta>) {
    let mut director = lock_director(&session.source.director);
    let position = director.peek();
    let shot = position.and_then(|position| director.playlist().shots.get(position.index));
    let run = shot.and_then(|shot| session.source.run(shot.run));
    let frame = shot.and_then(|shot| session.source.frame(shot.run, shot.item));
    (
        run.map(|run| Arc::clone(&run.passport)),
        frame.and_then(|frame| frame.capture),
    )
}

/// Записанный рычаг частоты: движок получает его вместе с просимым режимом.
fn recorded_mechanism(session: &Session) -> FrameRateMechanism {
    recorded_now(session)
        .0
        .map_or(FrameRateMechanism::HalDefault, |passport| passport.frame_rate_mechanism)
}

fn configure_failure(detail: &str) -> ConfigureFailure {
    ConfigureFailure::Backend(BackendFailure {
        operation: "configure_session",
        code: 0,
        detail: detail.to_owned(),
    })
}

impl Drop for ReplayCameraBackend {
    fn drop(&mut self) {
        self.primary = None;
        self.standby.clear();
        self.secondary = None;
        let leaked = self.stage.reaper.leaked();
        if leaked > 0 {
            self.stage.journal().record(&Record::BuffersLeaked { buffers: leaked });
        }
        self.stage.journal().flush();
    }
}
