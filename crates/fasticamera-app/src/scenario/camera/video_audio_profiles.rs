//! Сценарии приёмки сессии 04 (`video-audio-profiles` и `video-audio-clap`):
//! проверка «Вендорской» (`AudioRecord CAMCORDER`) и «Своей» (`AAudio UNPROCESSED` + Rust DSP)
//! аудиосистем, контейнеров `AAC (.mp4)` и `WAV/LPCM 16/24-bit (.mov)`, маршрутизации
//! источников (`A1`/`A3`), телеметрии `VA5` и защиты музыки `VD13`.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::stream::{StreamMode, TargetFrameRate};
use render_loop::viewfinder::VideoProbeChainMode;
use serde::Serialize;
use shell_contract::commands::CommandOutcome;
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptKind};
use shell_contract::permission::AudioPermission;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioDspSettings, AudioFormat, AudioGainDb, AudioLimiterToggle,
    AudioPipelineMode, AudioRecordingConfig, AudioSourceKind, LowSpaceWarningThreshold, PcmBitDepth,
    ResolvedVideoProfile, StorageDestination, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps,
    VideoProfileRequest, VideoResolution, VideoStopReason, WindFilterHpf, resolve_video_profile,
};
use video_output::CoordinatorAction;

use super::detail::emit_details;
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::viewfinder_session::{SessionTick, SessionTiming, ViewfinderSession};
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::gpu_services::{RenderObservation, ValidationState};
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::video_recording::{ProductVideoRecorder, SystemBoottimeClock, VideoStopOutcome};

const AUDIO_PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const CODEC_FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const WARMUP_TIMEOUT_MS: u64 = 8_000;
const PROFILES_CLIP_MS: u64 = 2_000;
const CLAP_CLIP_MS: u64 = 5_500;
const CLAP_PROMPT_AT_MS: u64 = 1_500;
const PROFILES_DIR: &str = "video_audio_profiles";
const CLAP_DIR: &str = "video_audio_clap";

/// Вариант сценария приёмки звука сессии 04.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoAudioRunKind {
    /// Автоматическая матрица из 4 клипов (`Vendor AAC`, `OwnDsp AAC`, `OwnDsp WAV24`, `OwnDsp WAV16+HPF`).
    Profiles,
    /// Интерактивная запись 2 клипов с хлопком для замера `|audio − video| <= 15 мс`.
    Clap,
}

pub struct VideoAudioProfilesScenario {
    kind: VideoAudioRunKind,
    run: Option<AudioProfilesRun>,
}

impl VideoAudioProfilesScenario {
    pub fn new(kind: VideoAudioRunKind) -> Self {
        Self { kind, run: None }
    }
}

#[derive(Clone)]
struct AudioClipJob {
    label: &'static str,
    profile: ResolvedVideoProfile,
    audio: AudioRecordingConfig,
    output_path: String,
    clap_prompt: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
struct AudioClipEntry {
    label: &'static str,
    pipeline: &'static str,
    container: &'static str,
    actual_backend: Option<String>,
    requested_source: String,
    actual_source: Option<String>,
    fell_back_to_built_in: bool,
    bluetooth_hfp_warning: bool,
    timestamps_available: u64,
    timestamps_unavailable: u64,
    va5_peak_l_dbfs: f32,
    va5_rms_l_dbfs: f32,
    a2dp_before: bool,
    a2dp_during: bool,
    a2dp_after: bool,
    bluetooth_sco_on: bool,
    audio_mode: i32,
    encoded_video_frames: u64,
    encoded_audio_frames: u64,
    cpu_video_frame_copies: u64,
    file_size_bytes: u64,
    file_path: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct AudioProfilesReport {
    kind: &'static str,
    clips_total: usize,
    clips_passed: usize,
    clips_failed: usize,
    cpu_video_frame_copies: u64,
    bluetooth_sco_activated_unexpectedly: bool,
    clips: Vec<AudioClipEntry>,
    validation_state: Option<ValidationState>,
    validation_errors: u64,
    validation_warnings: u64,
    violations: Vec<String>,
}

enum Phase {
    WaitingAudioPermission {
        deadline: Deadline,
    },
    PreparingViewfinder,
    WaitingFirstFrame {
        baseline_composed: u64,
        timeout: Deadline,
    },
    RecordingClip {
        prompt_at: Option<Deadline>,
        prompt_shown: bool,
        until: Deadline,
    },
}

struct AudioProfilesRun {
    kind: VideoAudioRunKind,
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<AudioClipJob>,
    current_idx: usize,
    phase: Phase,
    report: AudioProfilesReport,
    finished: bool,
}

impl ObservingScenario for VideoAudioProfilesScenario {
    fn name(&self) -> &'static str {
        match self.kind {
            VideoAudioRunKind::Profiles => "video-audio-profiles",
            VideoAudioRunKind::Clap => "video-audio-clap",
        }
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
        let vf_config = context.camera.scenarios().viewfinder.clone();
        let vf_base_step = match vf_config.headroom_step() {
            Ok(step) => step,
            Err(err) => return ScenarioStep::Finished(failed(format!("headroom_step: {err}"))),
        };
        let vf_timing = SessionTiming::of(&vf_config);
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
        .with_audio_capture(audio_capture);

        let jobs = build_audio_jobs(self.kind);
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
        } else {
            match start_vf_60(context, running, &vf_base_step, vf_timing) {
                Ok(session) => (Some(session), Phase::PreparingViewfinder),
                Err(msg) => return ScenarioStep::Finished(failed(msg)),
            }
        };

        let kind_name = self.name();
        self.run = Some(AudioProfilesRun {
            kind: self.kind,
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs,
            current_idx: 0,
            phase,
            report: AudioProfilesReport {
                kind: kind_name,
                ..AudioProfilesReport::default()
            },
            finished: false,
        });
        context.emit_stage("started", stage_fields([("kind", kind_name.into())]));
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
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        if context.camera.running().is_err() {
            run.report.violations.push("камера остановлена вне сценария".to_owned());
            return self.finish_now(context);
        }
        if run.tick(context) {
            return self.finish_now(context);
        }
        ScenarioStep::Continue
    }
}

impl VideoAudioProfilesScenario {
    fn finish_now(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(mut run) = self.run.take() else {
            return ScenarioStep::Finished(failed("потеряно состояние сценария"));
        };
        let _ = context.services.operator_prompt.clear();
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
        if report.bluetooth_sco_activated_unexpectedly {
            report
                .violations
                .push("VD13 нарушено: включился Bluetooth SCO при встроенном/USB-микрофоне".to_owned());
        }

        let items: Vec<_> = report
            .clips
            .iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect();
        if !items.is_empty() {
            emit_details(context, "detail_audio_profile_clips", items);
        }
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl AudioProfilesRun {
    fn tick(&mut self, context: &mut ScenarioContext<'_>) -> bool {
        if let Phase::WaitingAudioPermission { deadline } = self.phase {
            if deadline.is_expired(context.now) {
                self.report.violations.push("таймаут ожидания RECORD_AUDIO".to_owned());
                return true;
            }
            return false;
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
            self.finish_current_job(context, reason);
            return self.advance_or_done();
        }

        match self.phase {
            Phase::WaitingAudioPermission { .. } => false,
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
                    let duration_ms = match self.kind {
                        VideoAudioRunKind::Profiles => PROFILES_CLIP_MS,
                        VideoAudioRunKind::Clap => CLAP_CLIP_MS,
                    };
                    let prompt_at = self.jobs[self.current_idx]
                        .clap_prompt
                        .map(|_| Deadline::after_millis(context.now, CLAP_PROMPT_AT_MS));
                    self.phase = Phase::RecordingClip {
                        prompt_at,
                        prompt_shown: false,
                        until: Deadline::after_millis(context.now, duration_ms),
                    };
                }
                false
            }
            Phase::RecordingClip {
                prompt_at,
                mut prompt_shown,
                until,
            } => {
                if !prompt_shown
                    && let Some(p_deadline) = prompt_at
                    && p_deadline.is_expired(context.now)
                {
                    if let Some(detail) = self.jobs[self.current_idx].clap_prompt {
                        let _ = context.services.operator_prompt.show(&OperatorPrompt::new(
                            OperatorPromptKind::Act,
                            "ХЛОПОК В ЛАДОШИ",
                            detail,
                        ));
                        context.emit_stage(
                            "clap_cue_shown",
                            stage_fields([("clip", self.jobs[self.current_idx].label.into())]),
                        );
                    }
                    prompt_shown = true;
                    self.phase = Phase::RecordingClip {
                        prompt_at,
                        prompt_shown,
                        until,
                    };
                }
                if !until.is_expired(context.now) {
                    return false;
                }
                let _ = context.services.operator_prompt.clear();
                self.finish_current_job(context, VideoStopReason::UserStopped);
                self.advance_or_done()
            }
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
        let target_override = Some(VideoOutputTarget::FilePath {
            path: job.output_path.clone(),
        });
        if let Err(err) = self.recorder.start(
            &job.profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            job.audio,
            VideoProbeChainMode::UnifiedVideoIsp,
            target_override,
        ) {
            let msg = format!("{}: старт: {err}", job.label);
            self.report.violations.push(msg.clone());
            self.push_failed_entry(&job, msg);
            return true;
        }
        context.emit_stage("audio_clip_started", stage_fields([("clip", job.label.into())]));
        let baseline_composed = render_obs
            .and_then(|s| s.backend.viewfinder.as_ref())
            .map_or(0, |vf| vf.video_probe.frames_composed);
        self.phase = Phase::WaitingFirstFrame {
            baseline_composed,
            timeout: Deadline::after_millis(context.now, WARMUP_TIMEOUT_MS),
        };
        false
    }

    fn finish_current_job(&mut self, context: &mut ScenarioContext<'_>, reason: VideoStopReason) {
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
            let audio_frames = summary.as_ref().map_or(0, |s| s.frames_written);
            if saved.telemetry.bytes_written == 0 || saved.telemetry.encoded_video_frames == 0 || audio_frames == 0 {
                let msg = format!(
                    "{}: пустой трек bytes={} v={} a={}",
                    job.label, saved.telemetry.bytes_written, saved.telemetry.encoded_video_frames, audio_frames
                );
                self.report.violations.push(msg.clone());
                entry_err = Some(msg);
            }
            if let Some(sum) = &summary {
                if sum.coexistence_during.bluetooth_sco_on && !sum.route.bluetooth_hfp_warning {
                    self.report.bluetooth_sco_activated_unexpectedly = true;
                }
                if let Some(audio_err) = &sum.error {
                    let msg = format!("{}: audio error: {audio_err}", job.label);
                    self.report.violations.push(msg.clone());
                    entry_err = Some(msg);
                }
            } else {
                let msg = format!("{}: отсутствует AudioPipelineSummary", job.label);
                self.report.violations.push(msg.clone());
                entry_err = Some(msg);
            }
            self.report.clips.push(AudioClipEntry {
                label: job.label,
                pipeline: pipeline_tag(job.audio.pipeline),
                container: container_tag(job.audio.format),
                actual_backend: summary.as_ref().map(|s| format!("{:?}", s.actual_backend)),
                requested_source: format!("{:?}", job.audio.source),
                actual_source: summary.as_ref().map(|s| format!("{:?}", s.route.actual_source)),
                fell_back_to_built_in: summary.as_ref().is_some_and(|s| s.route.fell_back_to_built_in),
                bluetooth_hfp_warning: summary.as_ref().is_some_and(|s| s.route.bluetooth_hfp_warning),
                timestamps_available: summary.as_ref().map_or(0, |s| s.timestamps_available),
                timestamps_unavailable: summary.as_ref().map_or(0, |s| s.timestamps_unavailable),
                va5_peak_l_dbfs: summary.as_ref().map_or(-144.0, |s| s.final_levels.peak_dbfs()[0]),
                va5_rms_l_dbfs: summary.as_ref().map_or(-144.0, |s| s.final_levels.rms_dbfs()[0]),
                a2dp_before: summary.as_ref().is_some_and(|s| s.coexistence_before.a2dp_music_active),
                a2dp_during: summary.as_ref().is_some_and(|s| s.coexistence_during.a2dp_music_active),
                a2dp_after: summary.as_ref().is_some_and(|s| s.coexistence_after.a2dp_music_active),
                bluetooth_sco_on: summary.as_ref().is_some_and(|s| s.coexistence_during.bluetooth_sco_on),
                audio_mode: summary.as_ref().map_or(0, |s| s.coexistence_during.audio_mode),
                encoded_video_frames: saved.telemetry.encoded_video_frames,
                encoded_audio_frames: audio_frames,
                cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
                file_size_bytes: saved.telemetry.bytes_written,
                file_path: saved.file_path.unwrap_or_else(|| job.output_path.clone()),
                error: entry_err,
            });
        } else if let Some(why) = err_text {
            let msg = format!("{}: {why}", job.label);
            self.report.violations.push(msg.clone());
            self.push_failed_entry(&job, msg);
        }
    }

    fn push_failed_entry(&mut self, job: &AudioClipJob, msg: String) {
        self.report.clips.push(AudioClipEntry {
            label: job.label,
            pipeline: pipeline_tag(job.audio.pipeline),
            container: container_tag(job.audio.format),
            actual_backend: None,
            requested_source: format!("{:?}", job.audio.source),
            actual_source: None,
            fell_back_to_built_in: false,
            bluetooth_hfp_warning: false,
            timestamps_available: 0,
            timestamps_unavailable: 0,
            va5_peak_l_dbfs: -144.0,
            va5_rms_l_dbfs: -144.0,
            a2dp_before: false,
            a2dp_during: false,
            a2dp_after: false,
            bluetooth_sco_on: false,
            audio_mode: 0,
            encoded_video_frames: 0,
            encoded_audio_frames: 0,
            cpu_video_frame_copies: 0,
            file_size_bytes: 0,
            file_path: job.output_path.clone(),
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

fn pipeline_tag(p: AudioPipelineMode) -> &'static str {
    match p {
        AudioPipelineMode::OwnDsp => "own_dsp",
        AudioPipelineMode::Vendor => "vendor",
    }
}

fn container_tag(f: AudioFormat) -> &'static str {
    match f {
        AudioFormat::Aac { .. } => "mp4_aac",
        AudioFormat::WavLpcm { bits } => match bits {
            PcmBitDepth::Bits16 => "mov_wav16",
            PcmBitDepth::Bits24 => "mov_wav24",
        },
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

fn build_audio_jobs(kind: VideoAudioRunKind) -> Vec<AudioClipJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let dir = match kind {
        VideoAudioRunKind::Profiles => PROFILES_DIR,
        VideoAudioRunKind::Clap => CLAP_DIR,
    };
    let make =
        |label: &'static str, ext: &'static str, audio: AudioRecordingConfig, clap_prompt: Option<&'static str>| {
            let req = VideoProfileRequest {
                resolution: VideoResolution::P1080,
                fps: VideoFps::Fps60,
                codec: VideoCodec::Hevc,
                color: VideoColorProfile::Sdr8Rec709,
                audio_format: audio.format,
                audio_pipeline: audio.pipeline,
                ..VideoProfileRequest::default()
            };
            AudioClipJob {
                label,
                profile: resolve_video_profile(&req, &limits),
                audio,
                output_path: format!("{dir}/{label}.{ext}"),
                clap_prompt,
            }
        };

    match kind {
        VideoAudioRunKind::Profiles => vec![
            make(
                "vendor_aac_mp4",
                "mp4",
                AudioRecordingConfig {
                    pipeline: AudioPipelineMode::Vendor,
                    format: AudioFormat::Aac {
                        bitrate_kbps: AacBitrateKbps::Kbps256,
                    },
                    source: AudioSourceKind::Auto,
                    dsp: AudioDspSettings::default(),
                },
                None,
            ),
            make(
                "owndsp_aac_mp4",
                "mp4",
                AudioRecordingConfig {
                    pipeline: AudioPipelineMode::OwnDsp,
                    format: AudioFormat::Aac {
                        bitrate_kbps: AacBitrateKbps::Kbps320,
                    },
                    source: AudioSourceKind::BuiltIn,
                    dsp: AudioDspSettings::default(),
                },
                None,
            ),
            make(
                "owndsp_wav24_mov",
                "mov",
                AudioRecordingConfig {
                    pipeline: AudioPipelineMode::OwnDsp,
                    format: AudioFormat::WavLpcm {
                        bits: PcmBitDepth::Bits24,
                    },
                    source: AudioSourceKind::BuiltIn,
                    dsp: AudioDspSettings::default(),
                },
                None,
            ),
            make(
                "owndsp_wav16_hpf_mov",
                "mov",
                AudioRecordingConfig {
                    pipeline: AudioPipelineMode::OwnDsp,
                    format: AudioFormat::WavLpcm {
                        bits: PcmBitDepth::Bits16,
                    },
                    source: AudioSourceKind::UsbC,
                    dsp: AudioDspSettings {
                        gain_db: AudioGainDb::try_from(6).unwrap_or_default(),
                        limiter: AudioLimiterToggle::On,
                        wind_hpf: WindFilterHpf::Hz80,
                        channels: AudioChannelLayout::Stereo,
                    },
                },
                None,
            ),
        ],
        VideoAudioRunKind::Clap => vec![
            make(
                "vendor_clap",
                "mp4",
                AudioRecordingConfig {
                    pipeline: AudioPipelineMode::Vendor,
                    format: AudioFormat::Aac {
                        bitrate_kbps: AacBitrateKbps::Kbps256,
                    },
                    source: AudioSourceKind::BuiltIn,
                    dsp: AudioDspSettings::default(),
                },
                Some("Сделайте 1 громкий хлопок ладонями перед камерой (Vendor AAC .mp4)"),
            ),
            make(
                "owndsp_clap",
                "mov",
                AudioRecordingConfig {
                    pipeline: AudioPipelineMode::OwnDsp,
                    format: AudioFormat::WavLpcm {
                        bits: PcmBitDepth::Bits24,
                    },
                    source: AudioSourceKind::BuiltIn,
                    dsp: AudioDspSettings::default(),
                },
                Some("Сделайте 1 громкий хлопок ладонями перед камерой (OwnDsp WAV24 .mov)"),
            ),
        ],
    }
}
