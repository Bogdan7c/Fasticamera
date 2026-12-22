//! Синхронное исполнение видеокоманд над [`ProductVideoRecorder`] на рабочем потоке службы.
//!
//! Драйвер превращает каждую команду в типизированный исход и событие, а не в «залипшее» состояние:
//! * отказ старта и любой автостоп возвращают рекордер в `Idle` сразу; причина уходит событием;
//! * готовность к старту экран считает только по текущей доступности носителя (см. [`StorageWatch`]);
//! * конец записи (по кнопке или автоматически) — событие с причиной и итогом сохранения.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use camera_contract::flash::VideoTorchMode;
use camera_screen::effect::VideoRecordingKind;
use camera_screen::{
    CheckedStorage, RawSceneReadiness, RecordingEndCause, RecordingEndResult, VideoCommandId, VideoCommandKind,
    VideoCommandOutcome, VideoCommandProblem, VideoFacts, VideoRecorderEvent, VideoScreenIntent,
};
use settings_contract::{LockCameraSetting, PhotoFormat, VideoRecordSoundSetting};
use shell_contract::thermal::ThermalStatus;
use video_contract::{
    AudioDspSettings, DualCamToggle, RecordingState, ResolvedVideoProfile, StabilizationSettings, TorchVideoMode,
    VideoAssistantFlags, VideoCameraRole, VideoCaptureKind, VideoDeviceLimits, VideoProfileRequest, VideoStopReason,
    resolve_video_profile,
};
use video_output::{CoordinatorAction, StoragePreflightSnapshot, evaluate_known_free_space};

use super::arm_requests::{capture_facing_of, preview_arm_request, quicktake_arm_request, quicktake_fps};
use super::config::AppPresence;
use super::live_orientation::forward_context_orientation;
use super::preview::{ArmAttempt, PreviewArmingControl, PreviewCommandRef, PreviewConditions, PreviewStep};
use super::screen_link::ScreenLink;
use super::storage_watch::{SpaceBudgetKey, StorageAction, StorageWatch, WatchConditions};
use crate::camera_screen_video::{RecordedVideoJournal, VideoPortContext};
use crate::gpu_services::{RenderObservation, RenderStatusSource};
use crate::scene_recording::SceneRecordingService;
use crate::video_recording::{
    DisarmOutcome, PreviewArmError, ProductVideoRecorder, RecordingStartParams, VideoStartFailure,
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStopOutcome,
};
use raw_series_recorder::StopReason;

mod scene_route;

const LOG_TARGET: &str = "fasticamera::video_control";

/// Последние применённые «живые» настройки рекордера (чтобы не дёргать его каждый кадр).
#[derive(Default)]
struct AppliedLiveSettings {
    dsp: Option<AudioDspSettings>,
    lock_camera: Option<LockCameraSetting>,
    record_sound: Option<VideoRecordSoundSetting>,
    stabilization: Option<StabilizationSettings>,
}

/// Исполнитель видеокоманд над продуктовым рекордером.
pub struct VideoRecorderDriver {
    recorder: ProductVideoRecorder,
    render_status: Arc<dyn RenderStatusSource>,
    limits: VideoDeviceLimits,
    journal: RecordedVideoJournal,
    applied: AppliedLiveSettings,
    assistant_overlays: VideoAssistantFlags,
    active_torch: Option<TorchVideoMode>,
    still_rx: Option<Receiver<Result<VideoStillCaptureOutcome, String>>>,
    storage: StorageWatch,
    context: VideoPortContext,
    presence: AppPresence,
    stop_finalize_timeout: Duration,
    /// Когда и под что взводить превью видео (D1, P2).
    preview: PreviewArmingControl,
    /// Связь с экраном (сценарий снимает экран и приносит свой рекордер — взвод службы ему мешал бы). Короткое
    /// снятие при переустановке за уход не считается, см. [`ScreenLink`].
    screen_link: ScreenLink,
    /// Служба RAW-сцены (sim-04); `None` — платформа сцен не подключена. Маршрут — в `scene_route`.
    scene: Option<SceneRecordingService>,
    /// Готовность кнопки записи снимать сцену (обновляется в тике службы и при смене контекста).
    scene_readiness: RawSceneReadiness,
}

impl VideoRecorderDriver {
    /// Драйвер с продуктовыми значениями ритма (их можно сменить [`Self::with_timing`]).
    pub fn new(
        recorder: ProductVideoRecorder,
        render_status: Arc<dyn RenderStatusSource>,
        limits: VideoDeviceLimits,
    ) -> Self {
        let timing = super::config::VideoControlTiming::default();
        Self {
            recorder,
            render_status,
            limits,
            journal: RecordedVideoJournal::default(),
            applied: AppliedLiveSettings::default(),
            assistant_overlays: VideoAssistantFlags::default(),
            active_torch: None,
            still_rx: None,
            storage: StorageWatch::new(timing.storage_recheck, timing.free_bytes_fresh_for),
            context: VideoPortContext::default(),
            presence: AppPresence::Foreground,
            stop_finalize_timeout: timing.stop_finalize_timeout,
            preview: PreviewArmingControl::new(timing.preview_arm_settle, timing.preview_arm_retry()),
            screen_link: ScreenLink::attached(timing.screen_detach_grace),
            scene: None,
            scene_readiness: RawSceneReadiness::NotArmed,
        }
    }

    /// Подключает общий журнал URI для наблюдения извне.
    #[must_use]
    pub fn with_journal(mut self, journal: RecordedVideoJournal) -> Self {
        self.journal = journal;
        self
    }

    /// Ритм опроса носителя и финализации (служба передаёт свой).
    pub(super) fn apply_timing(&mut self, timing: &super::config::VideoControlTiming) {
        self.storage = StorageWatch::new(timing.storage_recheck, timing.free_bytes_fresh_for);
        self.stop_finalize_timeout = timing.stop_finalize_timeout;
        self.preview
            .set_timing(timing.preview_arm_settle, timing.preview_arm_retry());
        self.screen_link.set_grace(timing.screen_detach_grace);
    }

    /// «Сейчас» по часам приложения (тем же, что у рекордера): от него считаются все сроки службы.
    pub(super) fn now(&self) -> Instant {
        self.recorder.time().instant()
    }

    /// Сколько настоящего времени спать до срока, до которого по часам приложения осталось `until_due`.
    pub(super) fn real_wait(&self, until_due: Duration) -> Duration {
        self.recorder.time().real_wait(until_due)
    }

    /// Идёт ли запись (или пауза) — от этого зависит ритм опроса.
    pub(super) fn is_recording_active(&self) -> bool {
        self.scene_active()
            || matches!(
                self.recorder.recording_state(),
                RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
            )
    }

    /// Применяет новый контекст экрана: живые настройки рекордера и условия опроса носителя.
    pub(super) fn apply_context(&mut self, context: VideoPortContext) {
        self.sync_live_settings(&context);
        self.context = context;
        self.refresh_scene_readiness(self.now());
        // Поворот телефона — не взвод: рендеру уходит только «верх» (во время записи он отложит его до стопа).
        forward_context_orientation(&mut self.recorder, &self.context);
        self.storage.observe(&self.watch_conditions());
    }

    /// Применяет присутствие приложения (возвращение на экран — событие опроса носителя).
    pub(super) fn apply_presence(&mut self, presence: AppPresence) {
        self.presence = presence;
        self.storage.observe(&self.watch_conditions());
    }

    /// Экран подключён или снят (сценарий): ушедший насовсем экран снимает превью так же, как фон. Короткое снятие
    /// (переустановка рендера) льготный срок [`ScreenLink`] переживает без перевзвода: ни взвод, ни желание
    /// снятого экрана до его конца не трогаются.
    pub(super) fn apply_screen_attachment(&mut self, attached: bool, now: Instant) {
        self.screen_link.observe(attached, now);
    }

    /// Исполняет одну команду и возвращает события (исход и, для стопа, конец записи).
    pub(super) fn execute(
        &mut self,
        id: VideoCommandId,
        intent: VideoScreenIntent,
        context: &VideoPortContext,
    ) -> Vec<VideoRecorderEvent> {
        let kind = intent.kind();
        let mut events = Vec::new();
        if !matches!(kind, VideoCommandKind::ArmPreview | VideoCommandKind::DisarmPreview) {
            // Порядок очереди: накопленный взвод исполняется раньше любой следующей команды (старта прежде всего).
            let flush = self.preview.flush_before_other_command();
            events.extend(self.run_preview_step(flush));
        }
        // Нажатие записи при включённом «RAW Scene» снимает сцену: свой путь и свои события.
        if let VideoScreenIntent::StartRecording(start_kind) = &intent
            && Self::scene_chosen_for(*start_kind, context)
        {
            events.extend(self.execute_scene_start(id, context));
            return events;
        }
        let outcome = match intent {
            // Взвод превью отвечает сам (возможно позже — склейка пачки правок), см. `preview.rs`.
            VideoScreenIntent::ArmPreview(cause) => {
                let now = self.now();
                let conditions = self.preview_conditions(now);
                let step = self.preview.on_arm_requested(id, cause, context, now, conditions);
                return self.run_preview_step(step);
            }
            VideoScreenIntent::DisarmPreview => {
                let step = self
                    .preview
                    .on_disarm_requested(id, self.preview_conditions(self.now()));
                return self.run_preview_step(step);
            }
            VideoScreenIntent::StartRecording(kind) => self.start(kind, context),
            VideoScreenIntent::PauseRecording => self.pause_or_resume(PauseDirection::Pause),
            VideoScreenIntent::ResumeRecording => self.pause_or_resume(PauseDirection::Resume),
            VideoScreenIntent::StopRecording(reason) => {
                if self.scene_active() {
                    events.extend(self.stop_scene(StopReason::ByUser));
                    VideoCommandOutcome::Accepted
                } else if self.is_recording_active() {
                    let cause = end_cause_for(&reason);
                    events.push(self.finish_recording(reason, cause));
                    VideoCommandOutcome::Accepted
                } else {
                    VideoCommandOutcome::Refused(VideoCommandProblem::NotRecording)
                }
            }
            VideoScreenIntent::CaptureVideoStill => self.capture_still(context.photo_format),
            VideoScreenIntent::SetViewAssist(mode) => match self.recorder.set_view_assist(mode) {
                Ok(()) => VideoCommandOutcome::Accepted,
                Err(detail) => VideoCommandOutcome::Failed(VideoCommandProblem::PlatformFailed { detail }),
            },
            VideoScreenIntent::SetTorch(mode) => self.set_torch(mode),
            VideoScreenIntent::SetAssistantOverlays(flags) => {
                self.assistant_overlays = flags;
                VideoCommandOutcome::Accepted
            }
        };
        // Исход команды — после исходов поглощённого ею взвода, конец записи (если стоп) — следом.
        let position = events
            .iter()
            .position(|event| matches!(event, VideoRecorderEvent::RecordingEnded { .. }))
            .unwrap_or(events.len());
        events.insert(position, VideoRecorderEvent::CommandFinished { id, kind, outcome });
        events
    }

    /// Периодический тик: фото в видео, автостоп (USB, место, перегрев, фон, кодер).
    pub(super) fn poll_recording(&mut self) -> Option<VideoRecorderEvent> {
        self.drain_still_completion();
        if self.scene_active() {
            return self.poll_scene();
        }
        if !matches!(
            self.recorder.recording_state(),
            RecordingState::Recording | RecordingState::Paused
        ) {
            return None;
        }
        let observation = self.render_status.observe();
        let render_status = match &observation {
            RenderObservation::Live { status, .. } => Some(status.as_ref()),
            RenderObservation::Unavailable { .. } => None,
        };
        // Перегрев приходит сигналом прерывания (маршрутизатор событий), поэтому здесь `None`.
        match self.recorder.poll_tick(ThermalStatus::None, render_status) {
            CoordinatorAction::Continue => None,
            CoordinatorAction::NeedFinalize(reason) => {
                let cause = end_cause_for(&reason);
                Some(self.finish_recording(reason, cause))
            }
        }
    }

    /// Выключение службы: активная запись финализируется штатным путём остановки (камера, объектив, 3A
    /// возвращаются), файл сохраняется.
    pub(super) fn finalize_for_shutdown(&mut self) -> Option<VideoRecorderEvent> {
        if self.scene_active() {
            return self.stop_scene(StopReason::AppBackgrounded);
        }
        self.is_recording_active()
            .then(|| self.finish_recording(VideoStopReason::LifecycleInterrupted, RecordingEndCause::AppShutdown))
    }

    /// Обновляет знание о носителе в простое, если пора (см. [`StorageWatch`]).
    pub(super) fn refresh_storage_if_due(&mut self, now: Instant) {
        self.refresh_scene_readiness(now);
        if self.scene_active() || !matches!(self.recorder.recording_state(), RecordingState::Idle) {
            return;
        }
        let profile = self.resolve_profile(&self.context);
        let key = self.budget_key(&profile);
        let conditions = self.watch_conditions();
        let settings = &self.context.settings;
        match self.storage.decide(now, &conditions, key) {
            StorageAction::Nothing => {}
            StorageAction::Probe => {
                let snapshot = self.recorder.preflight_storage_availability(
                    &profile,
                    &settings.storage,
                    settings.low_space_warning,
                    &settings.audio,
                );
                self.storage.store_probe(snapshot, now, key);
            }
            StorageAction::Recompute => {
                let Some(report) = self
                    .storage
                    .snapshot_for(&settings.storage)
                    .and_then(StoragePreflightSnapshot::ready_report)
                    .cloned()
                else {
                    return;
                };
                let evaluation =
                    evaluate_known_free_space(report, &profile, settings.low_space_warning, &settings.audio);
                let snapshot = StoragePreflightSnapshot::from_evaluation(&settings.storage, evaluation);
                self.storage.store_recompute(snapshot, key);
            }
        }
    }

    /// Через сколько проснуться без событий.
    pub(super) fn next_wake_in(&self, now: Instant, recording_poll: Duration) -> Duration {
        if self.is_recording_active() || self.still_rx.is_some() {
            return recording_poll;
        }
        let storage_wake = self.storage.next_check_in(now, &self.watch_conditions());
        // Склейка правок взвода будит службу к сроку затишья, а снятый экран — к концу льготного срока.
        let preview_due = self.next_preview_due();
        let screen_gone = self.screen_link.gone_after().filter(|deadline| *deadline > now);
        [preview_due, screen_gone]
            .into_iter()
            .flatten()
            .fold(storage_wake, |wake, due| wake.min(due.saturating_duration_since(now)))
    }

    /// Текущие факты для экрана.
    pub(super) fn facts(&self) -> VideoFacts {
        let state = match self.recorder.recording_state() {
            // Сбой не «залипает»: драйвер сразу возвращает рекордер в `Idle`, а причину отдаёт событием.
            RecordingState::Failed(_) => RecordingState::Idle,
            other => other,
        };
        let active = matches!(
            state,
            RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
        );
        let idle_snapshot = self.storage.snapshot_for(&self.context.settings.storage);
        let idle_estimate = idle_snapshot.and_then(|snapshot| snapshot.space_estimate);
        let mut facts = VideoFacts {
            recording_state: state,
            recorded_duration_us: self.recorder.telemetry().recorded_duration_us,
            // Проверка носителя вместе с местом записи, которое проверяли: экран не подпишет ею другое место,
            // если пользователь уже сменил папку, а контекст службы ещё не догнал.
            storage: idle_snapshot.and_then(|snapshot| {
                snapshot.availability().map(|availability| CheckedStorage {
                    destination: snapshot.destination.clone(),
                    availability,
                })
            }),
            space_estimate: if active {
                self.recorder.space_estimate().or(idle_estimate)
            } else {
                idle_estimate
            },
            video_still_in_flight: self.still_rx.is_some(),
            assistant_overlays: self.assistant_overlays,
            active_torch: self.active_torch,
            raw_scene: None,
            raw_scene_readiness: RawSceneReadiness::NotArmed,
        };
        // Сцена (если идёт) и готовность к ней подменяют то, что знает видео.
        self.overlay_scene_facts(&mut facts);
        facts
    }

    // ---- Команды ----------------------------------------------------------------------------------------------

    fn start(&mut self, kind: VideoRecordingKind, context: &VideoPortContext) -> VideoCommandOutcome {
        if self.presence == AppPresence::Background {
            return VideoCommandOutcome::Refused(VideoCommandProblem::AppInBackground);
        }
        if self.is_recording_active() {
            return VideoCommandOutcome::Refused(VideoCommandProblem::RecorderBusy);
        }
        self.sync_live_settings(context);
        let settings = &context.settings;
        let params = RecordingStartParams {
            destination: settings.storage.clone(),
            warning_threshold: settings.low_space_warning,
            orientation_hint_degrees: context.orientation_degrees,
            audio_config: settings.audio,
            mp4_muxer: settings.mp4_muxer,
            target_override: None,
        };
        let started = match kind {
            // Режим `VIDEO`: превью уже взведено — старт только подключает кодер (ноль перенастроек камеры).
            VideoRecordingKind::Standard => {
                let profile = self.resolve_profile(context);
                self.recorder.start_on_armed_preview(&profile, params)
            }
            // QuickTake из `PHOTO`: ровно превью фото — взвод на текущем потоке без стабилизации + кодер.
            VideoRecordingKind::QuickTake => match self.quicktake_request(context) {
                Ok(request) => self.recorder.start_one_shot(&request, params),
                Err(failure) => Err(VideoStartFailure::PreviewArmFailed {
                    detail: failure.to_string(),
                }),
            },
        };
        match started {
            Ok(()) => VideoCommandOutcome::Accepted,
            Err(failure) => {
                tracing::warn!(target: LOG_TARGET, %failure, ?kind, "старт видеозаписи не удался");
                // Отказ не «залипает»: координатор сразу в `Idle`, знание о носителе обновится по событию.
                self.return_to_idle();
                self.storage.request_refresh();
                outcome_for_start_failure(failure)
            }
        }
    }

    /// Запрос разового взвода QuickTake: частота — у фото-потока, остальное — из настроек видео.
    fn quicktake_request(
        &self,
        context: &VideoPortContext,
    ) -> Result<crate::video_recording::VideoArmRequest, super::arm_requests::QuickTakeArmError> {
        let fps = quicktake_fps(self.recorder.current_stream_frame_rate())?;
        let request = VideoProfileRequest {
            // QuickTake — одна камера: `Dual-Cam` в нём не бывает.
            camera: VideoCameraRole::for_video_capture(DualCamToggle::Off, capture_facing_of(context.facing)),
            fps,
            stabilization: video_contract::StabilizationMode::Off,
            ..self.profile_request(context)
        };
        let profile = resolve_video_profile(&request, &self.limits);
        Ok(quicktake_arm_request(context, profile))
    }

    // ---- Взвод превью (D1, P2) ---------------------------------------------------------------------------------

    /// Состояние, от которого зависит решение о взводе.
    fn preview_conditions(&self, now: Instant) -> PreviewConditions {
        PreviewConditions {
            recording_active: self.is_recording_active(),
            // Ушедший насовсем экран (сценарий со своим рекордером) держать взвод не может — как в фоне.
            in_background: self.presence == AppPresence::Background || self.screen_link.is_gone(now),
            armed: self.recorder.is_preview_armed(),
        }
    }

    /// Взведено ли превью (для порядка паузы приложения: камеру отпускают, когда взвод снят).
    pub(super) fn is_preview_armed(&self) -> bool {
        self.recorder.is_preview_armed()
    }

    /// Тик службы: склейка правок дождалась затишья.
    pub(super) fn settle_preview_if_due(&mut self, now: Instant) -> Vec<VideoRecorderEvent> {
        let step = self.preview.settle_if_due(now);
        self.run_preview_step(step)
    }

    /// Конец итерации службы: снятие в фоне (после остановки записи), взвод по возврату и после записи.
    pub(super) fn reconcile_preview_lifecycle(&mut self, now: Instant) -> Vec<VideoRecorderEvent> {
        if self.screen_link.is_gone(now) {
            // Желание ушедшего экрана больше не действует: свежий экран заявит своё первой же сверкой.
            self.preview.forget_wish();
        }
        let step = self.preview.reconcile_lifecycle(self.preview_conditions(now), now);
        self.run_preview_step(step)
    }

    /// Исполняет решение о превью и отвечает исходом каждой поглощённой команде.
    fn run_preview_step(&mut self, step: PreviewStep) -> Vec<VideoRecorderEvent> {
        let (ids, outcome) = match step {
            PreviewStep::Nothing => return Vec::new(),
            PreviewStep::Arm { ids, context } => {
                self.sync_live_settings(&context);
                let profile = self.resolve_profile(&context);
                let request = preview_arm_request(&context, profile);
                let outcome = outcome_for_arm(self.recorder.arm_preview(&request));
                if matches!(outcome, VideoCommandOutcome::Accepted) {
                    // Телефон могли повернуть, пока взвод собирался (контекст команды старее последнего).
                    forward_context_orientation(&mut self.recorder, &self.context);
                }
                let attempt = match outcome {
                    VideoCommandOutcome::Accepted => ArmAttempt::Succeeded,
                    VideoCommandOutcome::Refused(_) | VideoCommandOutcome::Failed(_) => ArmAttempt::Failed,
                };
                self.preview.note_arm_result(attempt, self.now());
                (ids, outcome)
            }
            PreviewStep::Disarm { ids } => (ids, outcome_for_disarm(self.recorder.disarm_preview())),
        };
        if let VideoCommandOutcome::Failed(problem) | VideoCommandOutcome::Refused(problem) = &outcome {
            tracing::warn!(target: LOG_TARGET, ?problem, commands = ids.len(), "превью видео не взведено/не снято");
        }
        ids.into_iter()
            .map(|PreviewCommandRef { id, kind }| VideoRecorderEvent::CommandFinished {
                id,
                kind,
                outcome: outcome.clone(),
            })
            .collect()
    }

    /// Ближайший срок склейки взвода (служба просыпается к нему).
    pub(super) fn next_preview_due(&self) -> Option<Instant> {
        self.preview.next_due()
    }

    fn pause_or_resume(&mut self, direction: PauseDirection) -> VideoCommandOutcome {
        if self.scene_active() {
            return Self::refuse_pause_or_resume_during_scene(direction);
        }
        let expected = match direction {
            PauseDirection::Pause => RecordingState::Recording,
            PauseDirection::Resume => RecordingState::Paused,
        };
        if self.recorder.recording_state() != expected {
            return VideoCommandOutcome::Refused(VideoCommandProblem::NotRecording);
        }
        let result = match direction {
            PauseDirection::Pause => self.recorder.pause(),
            PauseDirection::Resume => self.recorder.resume(),
        };
        match result {
            Ok(_) => VideoCommandOutcome::Accepted,
            Err(detail) => VideoCommandOutcome::Failed(VideoCommandProblem::PlatformFailed { detail }),
        }
    }

    fn capture_still(&mut self, photo_format: PhotoFormat) -> VideoCommandOutcome {
        if self.scene_active() {
            return Self::refuse_still_during_scene();
        }
        if !self.is_recording_active() {
            return VideoCommandOutcome::Refused(VideoCommandProblem::NotRecording);
        }
        let choice = match photo_format {
            PhotoFormat::Heif => VideoStillFormatChoice::Heif,
            PhotoFormat::Jpeg => VideoStillFormatChoice::Jpeg,
        };
        match self.recorder.trigger_video_still(choice) {
            Ok(rx) => {
                self.still_rx = Some(rx);
                VideoCommandOutcome::Accepted
            }
            Err(detail) => VideoCommandOutcome::Failed(VideoCommandProblem::PlatformFailed { detail }),
        }
    }

    fn set_torch(&mut self, mode: TorchVideoMode) -> VideoCommandOutcome {
        self.active_torch = Some(mode);
        if !self.recorder.has_camera() {
            return VideoCommandOutcome::Accepted;
        }
        let mapped = match mode {
            TorchVideoMode::Off => VideoTorchMode::Off,
            TorchVideoMode::On => VideoTorchMode::On,
            TorchVideoMode::Auto => VideoTorchMode::Auto,
        };
        match self.recorder.set_video_torch(mapped) {
            Ok(()) => VideoCommandOutcome::Accepted,
            Err(detail) => VideoCommandOutcome::Failed(VideoCommandProblem::PlatformFailed { detail }),
        }
    }

    // ---- Внутреннее -------------------------------------------------------------------------------------------

    /// Останавливает запись штатным путём рекордера и возвращает событие конца записи. Рекордер — сразу в `Idle`.
    fn finish_recording(&mut self, reason: VideoStopReason, cause: RecordingEndCause) -> VideoRecorderEvent {
        let stopped = self
            .recorder
            .stop_and_finalize(reason, self.render_status.as_ref(), self.stop_finalize_timeout);
        let result = match stopped {
            Ok(VideoStopOutcome::Saved(saved)) | Ok(VideoStopOutcome::SavedWithReason { saved, .. }) => {
                self.journal.record_video(saved.media_uri.clone());
                RecordingEndResult::Saved {
                    media_uri: saved.media_uri,
                }
            }
            Ok(VideoStopOutcome::Failed(failure)) => RecordingEndResult::Lost {
                detail: format!("{failure:?}"),
            },
            Err(detail) => RecordingEndResult::Lost { detail },
        };
        if let RecordingEndResult::Lost { detail } = &result {
            tracing::error!(target: LOG_TARGET, %detail, ?cause, "видеозапись не сохранена");
        }
        self.return_to_idle();
        self.storage.request_refresh();
        VideoRecorderEvent::RecordingEnded { cause, result }
    }

    /// Возвращает координатор в `Idle` после конца записи или отказа старта.
    fn return_to_idle(&mut self) {
        if let Err(error) = self.recorder.reset_to_idle() {
            // Сюда попадаем, только если запись ещё активна — тогда `Idle` и не нужен; это сигнал о гонке.
            tracing::error!(target: LOG_TARGET, %error, "рекордер не вернулся в Idle");
        }
    }

    fn drain_still_completion(&mut self) {
        let Some(rx) = &self.still_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(saved)) => {
                self.journal.record_still(saved.uri);
                self.still_rx = None;
            }
            Ok(Err(error)) => {
                tracing::warn!(target: LOG_TARGET, %error, "фото во время видео не сохранено");
                self.still_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                tracing::warn!(target: LOG_TARGET, "фото во время видео: исполнитель пропал без ответа");
                self.still_rx = None;
            }
        }
    }

    fn sync_live_settings(&mut self, context: &VideoPortContext) {
        let settings = &context.settings;
        if self.applied.dsp != Some(settings.audio.dsp) {
            self.applied.dsp = Some(settings.audio.dsp);
            self.recorder.update_dsp_live(settings.audio.dsp);
        }
        if self.applied.lock_camera != Some(settings.lock_camera) {
            self.applied.lock_camera = Some(settings.lock_camera);
            self.recorder.set_lock_camera(settings.lock_camera);
        }
        if self.applied.record_sound != Some(settings.record_sound) {
            self.applied.record_sound = Some(settings.record_sound);
            self.recorder.set_record_sound(settings.record_sound);
        }
        if self.applied.stabilization != Some(settings.stabilization) {
            self.applied.stabilization = Some(settings.stabilization);
            self.recorder.set_stabilization_settings(settings.stabilization);
        }
    }

    fn watch_conditions(&self) -> WatchConditions {
        WatchConditions {
            destination: self.context.settings.storage.clone(),
            screen_mode: self.context.screen_mode,
            presence: self.presence,
        }
    }

    fn budget_key(&self, profile: &ResolvedVideoProfile) -> SpaceBudgetKey {
        SpaceBudgetKey {
            video_bitrate: profile.bitrate_kbps,
            audio_format: self.context.settings.audio.format,
            records_audio: profile.records_audio,
            warning_threshold: self.context.settings.low_space_warning,
        }
    }

    fn resolve_profile(&self, context: &VideoPortContext) -> ResolvedVideoProfile {
        resolve_video_profile(&self.profile_request(context), &self.limits)
    }

    fn profile_request(&self, context: &VideoPortContext) -> VideoProfileRequest {
        let settings = &context.settings;
        let camera = VideoCameraRole::for_video_capture(settings.dual_cam.enabled, capture_facing_of(context.facing));
        VideoProfileRequest {
            camera,
            capture_kind: VideoCaptureKind::Standard,
            resolution: settings.resolution,
            fps: settings.fps,
            codec: settings.codec,
            color: settings.color,
            view_assist: settings.view_assist,
            bitrate_preset: settings.bitrate_preset,
            stabilization: settings.stabilization.mode,
            audio_format: settings.audio.format,
            audio_pipeline: settings.audio.pipeline,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PauseDirection {
    Pause,
    Resume,
}

/// Причина конца записи для экрана по причине остановки рекордера.
fn end_cause_for(reason: &VideoStopReason) -> RecordingEndCause {
    match reason {
        VideoStopReason::UserStopped => RecordingEndCause::UserStop,
        VideoStopReason::LifecycleInterrupted => RecordingEndCause::AppBackground,
        VideoStopReason::ThermalCriticalFinalized => RecordingEndCause::ThermalCritical,
        VideoStopReason::StorageFullHardStop => RecordingEndCause::StorageFull,
        VideoStopReason::UsbOtgDisconnected => RecordingEndCause::UsbDisconnected,
        VideoStopReason::EncoderOrMuxerError { detail } => RecordingEndCause::EncoderError { detail: detail.clone() },
        VideoStopReason::CameraStreamError { detail } => RecordingEndCause::CameraLost { detail: detail.clone() },
    }
}

/// Отказ (носитель, фаза) против сбоя (кодер, рендер) — экран показывает разные баннеры.
fn outcome_for_start_failure(failure: VideoStartFailure) -> VideoCommandOutcome {
    match failure {
        VideoStartFailure::UsbStorageMissing { .. } => {
            VideoCommandOutcome::Refused(VideoCommandProblem::UsbStorageMissing)
        }
        VideoStartFailure::FolderUnavailable { .. } => {
            VideoCommandOutcome::Refused(VideoCommandProblem::FolderUnavailable)
        }
        VideoStartFailure::StorageFull => VideoCommandOutcome::Refused(VideoCommandProblem::StorageFull),
        VideoStartFailure::StorageCheckFailed { .. } => {
            VideoCommandOutcome::Refused(VideoCommandProblem::StorageCheckFailed)
        }
        VideoStartFailure::NotIdle => VideoCommandOutcome::Refused(VideoCommandProblem::RecorderBusy),
        VideoStartFailure::EncoderFailed { detail } => {
            VideoCommandOutcome::Failed(VideoCommandProblem::EncoderFailed { detail })
        }
        VideoStartFailure::PreviewChainRejected { detail } => {
            VideoCommandOutcome::Failed(VideoCommandProblem::PreviewChainFailed { detail })
        }
        VideoStartFailure::PreviewNotArmed => VideoCommandOutcome::Refused(VideoCommandProblem::PreviewNotArmed),
        VideoStartFailure::PreviewSpecMismatch { detail } => {
            VideoCommandOutcome::Refused(VideoCommandProblem::PreviewSpecMismatch { detail })
        }
        VideoStartFailure::PreviewArmFailed { detail } => {
            VideoCommandOutcome::Failed(VideoCommandProblem::PreviewChainFailed { detail })
        }
    }
}

/// Исход команды взвода: заперто записью — отказ «спецификацию держит запись» (не баннер), сбой взвода — с причиной.
fn outcome_for_arm<T>(result: Result<T, PreviewArmError>) -> VideoCommandOutcome {
    match result {
        Ok(_) => VideoCommandOutcome::Accepted,
        Err(PreviewArmError::RecordingLocked) => {
            VideoCommandOutcome::Refused(VideoCommandProblem::PreviewLockedByRecording)
        }
        Err(PreviewArmError::Failed(failure)) => VideoCommandOutcome::Failed(VideoCommandProblem::PreviewArmFailed {
            detail: failure.to_string(),
        }),
    }
}

/// Исход команды снятия взвода. Камера, вернувшаяся к базе не целиком, — сбой с перечнем причин (а не «принято»):
/// база сохранена в рекордере, повтор снятия или следующий взвод её доделает.
fn outcome_for_disarm(result: Result<DisarmOutcome, PreviewArmError>) -> VideoCommandOutcome {
    match result {
        Ok(DisarmOutcome::RestoreIncomplete { failures }) => {
            let detail = failures.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ");
            VideoCommandOutcome::Failed(VideoCommandProblem::PreviewArmFailed {
                detail: format!("камера не вернулась к базе: {detail}"),
            })
        }
        // Рендер не подтвердил снятие видеопути (срок или недоставка): камеру вернули, но лизинги кадров могли
        // остаться у рендера — это сбой, а не «принято» (добавлено пакетом C вместе с асинхронным `Disarm`).
        Ok(DisarmOutcome::RenderTeardownUnconfirmed {
            render,
            restore_failures,
        }) => {
            let restore = restore_failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            VideoCommandOutcome::Failed(VideoCommandProblem::PreviewArmFailed {
                detail: format!("рендер не подтвердил снятие видеопути ({render:?}); возврат камеры: [{restore}]"),
            })
        }
        Ok(DisarmOutcome::Disarmed | DisarmOutcome::NothingArmed) => VideoCommandOutcome::Accepted,
        Err(error) => outcome_for_arm::<()>(Err(error)),
    }
}
