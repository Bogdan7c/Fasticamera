//! Сценарий приёмки сессии 05 (`video-storage-otg`):
//! * строгий префлайт-отказ при отключённом USB OTG до запуска камеры/кодера;
//! * сохранение в `DCIM/Camera` (MediaStore `IS_PENDING = 1 -> 0`) через `SystemMediaMuxer`;
//! * переключение `.mp4` в рантайме на `RustIsomMuxer` (`AAC-LC` `mp4a` + `esds` + `elst`);
//! * при отсутствии сохранённого SAF-доступа разовый запрос пикера `ACTION_OPEN_DOCUMENT_TREE`
//!   и прямая запись 4K60 `.mov` / `.mp4` на смонтированный USB OTG без временных файлов.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::stream::{StreamMode, TargetFrameRate};
use render_loop::viewfinder::VideoProbeChainMode;
use shell_contract::commands::{CommandOutcome, PlatformCommand};
use shell_contract::event::ShellEventKind;
use shell_contract::permission::AudioPermission;
use shell_contract::saf_storage::{SafPickRequest, SafPickRequestId, SafStorageService};
use shell_contract::thermal::ThermalStatus;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, Mp4MuxerBackend, RecordingState, StorageDestination, UriRef,
    VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    resolve_video_profile,
};
use video_output::CoordinatorAction;

use super::detail::emit_details;
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::video_storage_otg_report::{
    StorageClipEntry, StorageClipJob, StorageOtgReport, build_storage_jobs, discover_ready_usb_otg,
};
use super::viewfinder_session::{SessionTick, SessionTiming, ViewfinderSession};
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::gpu_services::RenderObservation;
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::video_recording::{ProductVideoRecorder, SystemBoottimeClock, VideoStopOutcome};

const AUDIO_PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const SAF_PICKER_TIMEOUT: Duration = Duration::from_secs(90);
const RESUME_AFTER_PICKER_TIMEOUT: Duration = Duration::from_secs(15);
const CODEC_FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const WARMUP_TIMEOUT_MS: u64 = 8_000;
const CLIP_DURATION_MS: u64 = 2_000;
const MISSING_USB_TREE_URI: &str = "content://com.android.externalstorage.documents/tree/DEAD-BEEF%3AFastiCameraTest";

pub struct VideoStorageOtgScenario {
    run: Option<StorageOtgRun>,
}

impl VideoStorageOtgScenario {
    pub fn new() -> Self {
        Self { run: None }
    }
}

enum Phase {
    WaitingAudioPermission {
        deadline: Deadline,
    },
    WaitingSafPicker {
        deadline: Deadline,
    },
    WaitingResumeAfterPicker {
        deadline: Deadline,
    },
    PreparingViewfinder,
    WaitingFirstFrame {
        baseline_composed: u64,
        timeout: Deadline,
    },
    RecordingClip {
        until: Deadline,
        sample_space_ok: bool,
        sample_free_bytes: u64,
        sample_remaining_seconds: u64,
    },
}

struct StorageOtgRun {
    saf_storage: Arc<dyn SafStorageService>,
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<StorageClipJob>,
    current_idx: usize,
    rejection_checked: bool,
    phase: Phase,
    report: StorageOtgReport,
    finished: bool,
}

impl ObservingScenario for VideoStorageOtgScenario {
    fn name(&self) -> &'static str {
        "video-storage-otg"
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let running = match context.camera.running() {
            Ok(r) => r,
            Err(unavailable) => return ScenarioStep::Finished(failed(unavailable.to_string())),
        };
        let Some(rec_service) = context.services.video_recorder.clone() else {
            return ScenarioStep::Finished(failed("VideoRecorderService не подключён в ShellServices"));
        };
        let Some(audio_capture) = context.services.audio_capture.clone() else {
            return ScenarioStep::Finished(failed("AudioCaptureService не подключён в ShellServices"));
        };
        let Some(shutter_sound) = context.services.shutter_sound.clone() else {
            return ScenarioStep::Finished(failed("ShutterSoundService не подключён в ShellServices"));
        };
        let Some(saf_storage) = context.services.saf_storage.clone() else {
            return ScenarioStep::Finished(failed("SafStorageService не подключён в ShellServices"));
        };
        let vf_config = context.camera.scenarios().viewfinder.clone();
        let vf_base_step = match vf_config.headroom_step() {
            Ok(step) => step,
            Err(err) => return ScenarioStep::Finished(failed(format!("headroom_step: {err}"))),
        };
        let vf_timing = SessionTiming::of(&vf_config);

        let (persisted_count, ready_usb, usb_status) = discover_ready_usb_otg(&*saf_storage);
        let jobs = build_storage_jobs(ready_usb.as_ref().map(|(uri, _)| uri));

        let recorder = ProductVideoRecorder::new(
            Arc::clone(&rec_service),
            Arc::clone(&context.services.commands),
            Arc::clone(&context.services.haptics),
            shutter_sound,
            context.gpu.render_control(),
            Arc::new(SystemBoottimeClock),
        )
        .with_camera(running.handle().clone())
        // Журнал «чёрный ящик» (E16): запуск сценария с `-e flight_recorder on` снимает журнал без нажатий.
        .with_recording_journal(crate::flight_recorder::scenario_recording_journal())
        .with_video_pool_plan(context.camera.video_pool_plan())
        .with_audio_capture(audio_capture)
        .with_saf_storage(Arc::clone(&saf_storage));

        let (viewfinder, phase) = if !rec_service.has_audio_permission() {
            match rec_service.request_audio_permission() {
                CommandOutcome::Queued => (
                    None,
                    Phase::WaitingAudioPermission {
                        deadline: Deadline::after_millis(
                            context.now,
                            u64::try_from(AUDIO_PERMISSION_TIMEOUT.as_millis()).unwrap_or(60_000),
                        ),
                    },
                ),
                other => return ScenarioStep::Finished(failed(format!("запрос RECORD_AUDIO отклонён: {other:?}"))),
            }
        } else if ready_usb.is_none() && persisted_count == 0 {
            if let Some(picker_phase) = request_saf_picker(context, &*saf_storage) {
                (None, picker_phase)
            } else {
                match start_vf_60(context, running, &vf_base_step, vf_timing) {
                    Ok(session) => (Some(session), Phase::PreparingViewfinder),
                    Err(msg) => return ScenarioStep::Finished(failed(msg)),
                }
            }
        } else {
            match start_vf_60(context, running, &vf_base_step, vf_timing) {
                Ok(session) => (Some(session), Phase::PreparingViewfinder),
                Err(msg) => return ScenarioStep::Finished(failed(msg)),
            }
        };

        let (usb_otg_tested, usb_otg_tree_uri, usb_otg_label) = match ready_usb {
            Some((uri, label)) => (true, Some(uri.as_str().to_owned()), Some(label)),
            None => (false, None, None),
        };
        self.run = Some(StorageOtgRun {
            saf_storage,
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs,
            current_idx: 0,
            rejection_checked: false,
            phase,
            report: StorageOtgReport {
                kind: "video-storage-otg",
                usb_otg_persisted_count: persisted_count,
                usb_otg_tested,
                usb_otg_tree_uri,
                usb_otg_label,
                usb_otg_status: usb_status,
                ..StorageOtgReport::default()
            },
            finished: false,
        });
        context.emit_stage("started", stage_fields([("kind", "video-storage-otg".into())]));
        ScenarioStep::Continue
    }

    fn on_event(&mut self, event: ObservedEvent, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        if let Some(perm) = event.audio_permission
            && matches!(run.phase, Phase::WaitingAudioPermission { .. })
        {
            match perm {
                AudioPermission::Granted => {
                    if !run.report.usb_otg_tested
                        && run.report.usb_otg_persisted_count == 0
                        && let Some(picker_phase) = request_saf_picker(context, &*run.saf_storage)
                    {
                        run.phase = picker_phase;
                        return ScenarioStep::Continue;
                    }
                    let Ok(running) = context.camera.running() else {
                        run.report.violations.push("камера остановлена вне сценария".to_owned());
                        return self.finish_now(context);
                    };
                    match start_vf_60(context, running, &run.vf_base_step, run.vf_timing) {
                        Ok(session) => {
                            run.viewfinder = Some(session);
                            run.phase = Phase::PreparingViewfinder;
                        }
                        Err(msg) => {
                            run.report.violations.push(msg);
                            return self.finish_now(context);
                        }
                    }
                }
                AudioPermission::Denied | AudioPermission::DeniedPermanently | AudioPermission::Cancelled => {
                    run.report
                        .violations
                        .push(format!("разрешение RECORD_AUDIO не выдано: {perm:?}"));
                    return self.finish_now(context);
                }
            }
        }
        if matches!(run.phase, Phase::WaitingSafPicker { .. })
            && (event.kind == ShellEventKind::SafDirectoryPicked
                || event.failed_command == Some(PlatformCommand::RequestSafDirectoryTree))
        {
            run.refresh_usb_otg_after_picker();
            run.phase = Phase::WaitingResumeAfterPicker {
                deadline: Deadline::after_millis(
                    context.now,
                    u64::try_from(RESUME_AFTER_PICKER_TIMEOUT.as_millis()).unwrap_or(15_000),
                ),
            };
        }
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        let modal_wait = matches!(
            run.phase,
            Phase::WaitingAudioPermission { .. }
                | Phase::WaitingSafPicker { .. }
                | Phase::WaitingResumeAfterPicker { .. }
        );
        if !modal_wait && context.camera.running().is_err() {
            run.report.violations.push("камера остановлена вне сценария".to_owned());
            return self.finish_now(context);
        }
        if run.tick(context) {
            return self.finish_now(context);
        }
        ScenarioStep::Continue
    }
}

impl VideoStorageOtgScenario {
    fn finish_now(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(mut run) = self.run.take() else {
            return ScenarioStep::Finished(failed("потеряно состояние сценария"));
        };
        if !run.finished {
            let _ = run.recorder.stop_and_finalize(
                VideoStopReason::UserStopped,
                &*context.gpu.render,
                CODEC_FINISH_TIMEOUT,
            );
        }

        let mut report = run.report;
        if let RenderObservation::Live { status, validation } = context.gpu.render.observe() {
            report.validation_state = Some(validation);
            report.validation_errors = status.backend.validation_errors;
            report.validation_warnings = status.backend.validation_warnings;
            if status.backend.validation_errors > 0 || status.backend.validation_warnings > 0 {
                report.violations.push(format!(
                    "VVL: errors={}, warnings={}",
                    status.backend.validation_errors, status.backend.validation_warnings
                ));
            }
        }
        report.clips_total = report.clips.len();
        report.clips_passed = report.clips.iter().filter(|entry| entry.error.is_none()).count();
        report.clips_failed = report.clips_total.saturating_sub(report.clips_passed);

        let items: Vec<_> = report
            .clips
            .iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect();
        if !items.is_empty() {
            emit_details(context, "detail_storage_otg_clips", items);
        }
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl StorageOtgRun {
    fn refresh_usb_otg_after_picker(&mut self) {
        let (persisted_count, ready_usb, usb_status) = discover_ready_usb_otg(&*self.saf_storage);
        self.jobs = build_storage_jobs(ready_usb.as_ref().map(|(uri, _)| uri));
        self.report.usb_otg_persisted_count = persisted_count;
        self.report.usb_otg_status = usb_status;
        if let Some((uri, label)) = ready_usb {
            self.report.usb_otg_tested = true;
            self.report.usb_otg_tree_uri = Some(uri.as_str().to_owned());
            self.report.usb_otg_label = Some(label);
        }
    }

    fn tick(&mut self, context: &mut ScenarioContext<'_>) -> bool {
        match self.phase {
            Phase::WaitingAudioPermission { deadline } => {
                if deadline.is_expired(context.now) {
                    self.report.violations.push("таймаут ожидания RECORD_AUDIO".to_owned());
                    return true;
                }
                return false;
            }
            Phase::WaitingSafPicker { deadline } => {
                if deadline.is_expired(context.now) {
                    self.refresh_usb_otg_after_picker();
                    if self.report.usb_otg_status == "no_persisted_saf_trees" {
                        self.report.usb_otg_status = "saf_picker_timeout".to_owned();
                    }
                    self.phase = Phase::WaitingResumeAfterPicker {
                        deadline: Deadline::after_millis(
                            context.now,
                            u64::try_from(RESUME_AFTER_PICKER_TIMEOUT.as_millis()).unwrap_or(15_000),
                        ),
                    };
                }
                return false;
            }
            Phase::WaitingResumeAfterPicker { deadline } => {
                if context.display.is_ready_to_draw()
                    && let Ok(running) = context.camera.running()
                {
                    match start_vf_60(context, running, &self.vf_base_step, self.vf_timing) {
                        Ok(session) => {
                            self.viewfinder = Some(session);
                            self.phase = Phase::PreparingViewfinder;
                            return false;
                        }
                        Err(msg) => {
                            self.report.violations.push(msg);
                            return true;
                        }
                    }
                }
                if deadline.is_expired(context.now) {
                    self.report
                        .violations
                        .push("камера не вернулась в активное состояние после SAF-пикера".to_owned());
                    return true;
                }
                return false;
            }
            Phase::PreparingViewfinder | Phase::WaitingFirstFrame { .. } | Phase::RecordingClip { .. } => {}
        }

        let Some(viewfinder) = self.viewfinder.as_mut() else {
            return false;
        };
        let Ok(running) = context.camera.running() else {
            return true;
        };
        match viewfinder.tick(context, running) {
            SessionTick::Preparing => return false,
            SessionTick::Failed(err) => {
                self.report.violations.push(err.describe());
                return true;
            }
            SessionTick::BecameLive(_) | SessionTick::Live(_) => {}
        }

        if !self.rejection_checked {
            self.rejection_checked = true;
            self.verify_missing_usb_rejection();
        }

        let thermal = context
            .thermal_policy
            .latest_reading()
            .map(|reading| reading.status)
            .unwrap_or(ThermalStatus::None);
        let render_obs = match context.gpu.render.observe() {
            RenderObservation::Live { status, .. } => Some(status),
            RenderObservation::Unavailable { .. } => None,
        };
        if let CoordinatorAction::NeedFinalize(reason) = self.recorder.poll_tick(thermal, render_obs.as_deref()) {
            self.finish_current_job(context, reason, false, 0, 0);
            return self.advance_or_done();
        }

        match self.phase {
            Phase::WaitingAudioPermission { .. }
            | Phase::WaitingSafPicker { .. }
            | Phase::WaitingResumeAfterPicker { .. } => false,
            Phase::PreparingViewfinder => self.begin_current_job(context, render_obs.as_deref()),
            Phase::WaitingFirstFrame {
                baseline_composed,
                timeout,
            } => {
                let current_composed = render_obs
                    .as_ref()
                    .and_then(|s| s.backend.viewfinder.as_ref())
                    .map_or(baseline_composed, |vf| vf.video_probe.frames_composed);
                if current_composed > baseline_composed || timeout.is_expired(context.now) {
                    self.phase = Phase::RecordingClip {
                        until: Deadline::after_millis(context.now, CLIP_DURATION_MS),
                        sample_space_ok: false,
                        sample_free_bytes: 0,
                        sample_remaining_seconds: 0,
                    };
                }
                false
            }
            Phase::RecordingClip {
                until,
                mut sample_space_ok,
                mut sample_free_bytes,
                mut sample_remaining_seconds,
            } => {
                if let Some(est) = self.recorder.space_estimate()
                    && est.free_bytes > 0
                    && est.remaining_seconds > 0
                {
                    sample_space_ok = true;
                    sample_free_bytes = est.free_bytes;
                    sample_remaining_seconds = est.remaining_seconds;
                }
                if !until.is_expired(context.now) {
                    self.phase = Phase::RecordingClip {
                        until,
                        sample_space_ok,
                        sample_free_bytes,
                        sample_remaining_seconds,
                    };
                    return false;
                }
                self.finish_current_job(
                    context,
                    VideoStopReason::UserStopped,
                    sample_space_ok,
                    sample_free_bytes,
                    sample_remaining_seconds,
                );
                self.advance_or_done()
            }
        }
    }

    fn verify_missing_usb_rejection(&mut self) {
        let Ok(missing_uri) = UriRef::try_from(MISSING_USB_TREE_URI.to_owned()) else {
            self.report
                .violations
                .push("некорректный тестовый MISSING_USB_TREE_URI".to_owned());
            return;
        };
        let profile = resolve_video_profile(
            &VideoProfileRequest {
                resolution: VideoResolution::P1080,
                fps: VideoFps::Fps60,
                codec: VideoCodec::Hevc,
                color: VideoColorProfile::Sdr8Rec709,
                ..VideoProfileRequest::default()
            },
            &VideoDeviceLimits::oneplus_cph2447(),
        );
        match self.recorder.start_with_mp4_muxer(
            &profile,
            StorageDestination::UsbOtgSaf(missing_uri),
            LowSpaceWarningThreshold::Gb5,
            90,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        ) {
            Ok(()) => {
                self.report
                    .violations
                    .push("ожидался отказ старта при отсутствующем USB OTG, но запись стартовала".to_owned());
            }
            Err(_) => {
                if matches!(
                    self.recorder.recording_state(),
                    RecordingState::Failed(VideoStopReason::UsbOtgDisconnected)
                ) {
                    self.report.usb_otg_unavailable_rejected = true;
                } else {
                    self.report.violations.push(format!(
                        "ожидался RecordingState::Failed(UsbOtgDisconnected), получено {:?}",
                        self.recorder.recording_state()
                    ));
                }
            }
        }
        if let Err(err) = self.recorder.reset_to_idle() {
            self.report
                .violations
                .push(format!("reset_to_idle после отказа USB OTG: {err}"));
        }
    }

    fn begin_current_job(
        &mut self,
        context: &mut ScenarioContext<'_>,
        render_obs: Option<&render_loop::thread::RenderStatus>,
    ) -> bool {
        let job = self.jobs[self.current_idx].clone();
        if let Err(err) = self.recorder.reset_to_idle() {
            self.report.violations.push(format!("reset_to_idle: {err}"));
            return true;
        }
        if let Err(err) = self.recorder.start_with_mp4_muxer(
            &job.profile,
            job.destination.clone(),
            LowSpaceWarningThreshold::Gb5,
            90,
            job.audio,
            VideoProbeChainMode::UnifiedVideoIsp,
            job.mp4_muxer,
            None,
        ) {
            let msg = format!("{}: старт: {err}", job.label);
            self.report.violations.push(msg.clone());
            self.push_failed_entry(&job, msg);
            return true;
        }
        context.emit_stage("storage_clip_started", stage_fields([("clip", job.label.into())]));
        let baseline_composed = render_obs
            .and_then(|s| s.backend.viewfinder.as_ref())
            .map_or(0, |vf| vf.video_probe.frames_composed);
        self.phase = Phase::WaitingFirstFrame {
            baseline_composed,
            timeout: Deadline::after_millis(context.now, WARMUP_TIMEOUT_MS),
        };
        false
    }

    fn finish_current_job(
        &mut self,
        context: &mut ScenarioContext<'_>,
        reason: VideoStopReason,
        sample_space_ok: bool,
        sample_free_bytes: u64,
        sample_remaining_seconds: u64,
    ) {
        let job = self.jobs[self.current_idx].clone();
        let outcome = match self
            .recorder
            .stop_and_finalize(reason, &*context.gpu.render, CODEC_FINISH_TIMEOUT)
        {
            Ok(out) => out,
            Err(err) => {
                let msg = format!("{}: finalize: {err}", job.label);
                self.report.violations.push(msg.clone());
                self.push_failed_entry(&job, msg);
                return;
            }
        };

        let summary = self.recorder.last_audio_summary();
        let (saved, err_text) = match outcome {
            VideoStopOutcome::Saved(s) | VideoStopOutcome::SavedWithReason { saved: s, .. } => (Some(s), None),
            VideoStopOutcome::Failed(why) => (None, Some(format!("{why:?}"))),
        };
        if let Some(saved) = saved {
            self.report.cpu_video_frame_copies += saved.telemetry.cpu_video_frame_copies;
            let mut entry_err = None;
            if !saved.telemetry.is_zero_copy_clean() {
                let msg = format!("{}: cpu_video_frame_copies != 0", job.label);
                self.report.violations.push(msg.clone());
                entry_err = Some(msg);
            }
            if !sample_space_ok {
                let msg = format!("{}: space_estimate не вернул ненулевой остаток", job.label);
                self.report.violations.push(msg.clone());
                entry_err = Some(msg);
            }
            if saved.media_uri.is_none()
                || saved.telemetry.bytes_written == 0
                || saved.telemetry.encoded_video_frames == 0
            {
                let msg = format!(
                    "{}: неполный результат uri={:?} bytes={} v={}",
                    job.label, saved.media_uri, saved.telemetry.bytes_written, saved.telemetry.encoded_video_frames
                );
                self.report.violations.push(msg.clone());
                entry_err = Some(msg);
            }
            let audio_frames = summary.as_ref().map_or(0, |s| s.frames_written);
            self.report.clips.push(StorageClipEntry {
                label: job.label,
                destination: job.destination_tag,
                muxer: job.muxer_tag,
                media_uri: saved.media_uri,
                file_path: saved.file_path,
                space_estimate_ok: sample_space_ok,
                space_free_bytes: sample_free_bytes,
                space_remaining_seconds: sample_remaining_seconds,
                encoded_video_frames: saved.telemetry.encoded_video_frames,
                encoded_audio_frames: audio_frames,
                cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
                file_size_bytes: saved.telemetry.bytes_written,
                error: entry_err,
            });
        } else if let Some(why) = err_text {
            let msg = format!("{}: {why}", job.label);
            self.report.violations.push(msg.clone());
            self.push_failed_entry(&job, msg);
        }
    }

    fn push_failed_entry(&mut self, job: &StorageClipJob, msg: String) {
        self.report.clips.push(StorageClipEntry {
            label: job.label,
            destination: job.destination_tag,
            muxer: job.muxer_tag,
            media_uri: None,
            file_path: None,
            space_estimate_ok: false,
            space_free_bytes: 0,
            space_remaining_seconds: 0,
            encoded_video_frames: 0,
            encoded_audio_frames: 0,
            cpu_video_frame_copies: 0,
            file_size_bytes: 0,
            error: Some(msg),
        });
    }

    fn advance_or_done(&mut self) -> bool {
        if self.current_idx + 1 >= self.jobs.len() {
            self.finished = true;
            return true;
        }
        self.current_idx += 1;
        self.phase = Phase::PreparingViewfinder;
        false
    }
}

fn request_saf_picker(context: &mut ScenarioContext<'_>, saf: &dyn SafStorageService) -> Option<Phase> {
    match saf.request_directory_tree(&SafPickRequest {
        id: SafPickRequestId(1),
        initial_tree_uri: None,
    }) {
        CommandOutcome::Queued => {
            context.emit_stage("saf_picker_requested", stage_fields([]));
            Some(Phase::WaitingSafPicker {
                deadline: Deadline::after_millis(
                    context.now,
                    u64::try_from(SAF_PICKER_TIMEOUT.as_millis()).unwrap_or(90_000),
                ),
            })
        }
        _ => None,
    }
}

fn start_vf_60(
    context: &ScenarioContext<'_>,
    running: &RunningCamera,
    base_step: &ResolvedStep,
    timing: SessionTiming,
) -> Result<ViewfinderSession, String> {
    let mut step = base_step.clone();
    let rate = TargetFrameRate::new(60).map_err(|err| err.to_string())?;
    step.mode = StreamMode {
        frame_rate: rate,
        ..base_step.mode
    };
    ViewfinderSession::start(context, running, &step, timing).map_err(|err| err.describe())
}
