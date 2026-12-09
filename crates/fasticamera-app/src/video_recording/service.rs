//! Продуктовый оркестратор видеозаписи приложения (`ProductVideoRecorder`).

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::flash::VideoRecordingActivity;
use camera_contract::stream::{StreamMode, TargetFrameRate};
use camera_contract::three_a::ThreeAProfile;
use camera_contract::zoom::VideoLensLockPolicy;
use camera_core::{CameraHandle, CameraState};
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{
    VideoProbeAttachRequest, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoStabilizationAttachConfig, VideoViewAssistMode,
};
use settings_contract::LockCameraSetting;
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::saf_storage::SafStorageService;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::{VideoOutputTarget, VideoRecorderService};
use video_contract::{
    AudioDspSettings, AudioLevelSnapshot, AudioRecordingConfig, AudioRouteStatus, LowSpaceWarningThreshold,
    Mp4MuxerBackend, RecordingSpaceEstimate, RecordingState, ResolvedVideoProfile, SpaceStatus, StorageDestination,
    VideoColorProfile, VideoRecordingTelemetry, VideoStopReason, ViewAssistMode,
};
use video_output::{
    CoordinatorAction, CoordinatorError, CoordinatorPhase, PauseOutcome, SavedRecording, VideoEncoderPort,
    VideoRecordingCoordinator,
};
use video_stabilization::{OisCompensationMode, VideoOrientationHint};

use super::audio_pipeline::AudioPipelineSummary;
use super::encoder_port::{DEFAULT_HDR_PEAK_NITS, ShellLifecycleGuard, ShellVideoEncoderPort};
use super::lifecycle::VideoInterruptSignal;
use super::stabilization::VideoStabilizationPlan;
use super::still_worker::{
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStillPlatformServices, start_video_still,
};
use crate::gpu_services::{RenderObservation, RenderStatusSource};
use crate::viewfinder_control::{ControlDelivery, RenderControl};
use crate::viewfinder_pacing_control::VideoLookAheadControl;

const RENDER_DETACH_TIMEOUT: Duration = Duration::from_secs(3);
const READOUT_SWITCH_TIMEOUT: Duration = Duration::from_secs(3);

/// Что нужно вернуть в исходное состояние после `Detach` или при откате неудавшегося `Attach`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveStabilizationRestore {
    restore_look_ahead: bool,
    restore_ois: bool,
    previous_stream_mode: Option<StreamMode>,
}

/// Итог остановки записи через [`ProductVideoRecorder`].
#[derive(Debug, Clone, PartialEq)]
pub enum VideoStopOutcome {
    Saved(SavedRecording),
    SavedWithReason {
        saved: SavedRecording,
        reason: VideoStopReason,
    },
    Failed(VideoStopReason),
}

/// Оркестратор продуктовой записи видео в `fasticamera-app`.
pub struct ProductVideoRecorder {
    encoder_port: Arc<ShellVideoEncoderPort>,
    coordinator: VideoRecordingCoordinator,
    pub(super) render: Arc<dyn RenderControl>,
    pub(super) camera: Option<CameraHandle>,
    look_ahead_control: Option<Arc<dyn VideoLookAheadControl>>,
    ois_mode: OisCompensationMode,
    lock_camera: LockCameraSetting,
    active_stab_restore: Option<ActiveStabilizationRestore>,
    previous_three_a_profile: Option<ThreeAProfile>,
    shutter_sound: Arc<dyn ShutterSoundService>,
    still_services: Option<VideoStillPlatformServices>,
    interrupt_signal: VideoInterruptSignal,
    active_extent: Option<(u32, u32)>,
    active_orientation_degrees: u32,
}

impl ProductVideoRecorder {
    pub fn new(
        recorder_service: Arc<dyn VideoRecorderService>,
        commands: Arc<dyn ShellCommands>,
        haptics: Arc<dyn HapticsService>,
        shutter_sound: Arc<dyn ShutterSoundService>,
        render: Arc<dyn RenderControl>,
        clock: Arc<dyn video_output::ClockPort>,
    ) -> Self {
        let encoder_port = Arc::new(ShellVideoEncoderPort::new(Arc::clone(&recorder_service)));
        let guard = Arc::new(ShellLifecycleGuard::new(recorder_service, commands, haptics));
        let coordinator =
            VideoRecordingCoordinator::new(Arc::clone(&encoder_port) as Arc<dyn VideoEncoderPort>, clock, guard);
        Self {
            encoder_port,
            coordinator,
            render,
            camera: None,
            look_ahead_control: None,
            // Решение A3: по умолчанию на основной задней камере включён гибридный OIS + гироскоп.
            ois_mode: OisCompensationMode::HybridWithOis,
            lock_camera: LockCameraSetting::Off,
            active_stab_restore: None,
            previous_three_a_profile: None,
            shutter_sound,
            still_services: None,
            interrupt_signal: VideoInterruptSignal::new(),
            active_extent: None,
            active_orientation_degrees: 0,
        }
    }

    #[must_use]
    pub fn with_camera(mut self, camera: CameraHandle) -> Self {
        self.camera = Some(camera);
        self
    }

    /// Подключает управление запасом кадров `look-ahead` пула `RawFrameStream`.
    #[must_use]
    pub fn with_look_ahead_control(mut self, control: Arc<dyn VideoLookAheadControl>) -> Self {
        self.look_ahead_control = Some(control);
        self
    }

    /// Задаёт режим учёта OIS при активной стабилизации (`HybridWithOis` или `PureGyro`).
    #[must_use]
    pub fn with_ois_mode(mut self, ois_mode: OisCompensationMode) -> Self {
        self.ois_mode = ois_mode;
        self
    }

    /// Меняет режим учёта OIS перед следующим запуском записи.
    pub fn set_ois_mode(&mut self, ois_mode: OisCompensationMode) {
        self.ois_mode = ois_mode;
    }

    /// Включает или выключает блокировку переключения задних камер во время записи (`A3`).
    #[must_use]
    pub fn with_lock_camera(mut self, lock_camera: LockCameraSetting) -> Self {
        self.lock_camera = lock_camera;
        self
    }

    /// Обновляет политику блокировки заднего объектива перед следующим запуском записи.
    pub fn set_lock_camera(&mut self, lock_camera: LockCameraSetting) {
        self.lock_camera = lock_camera;
    }

    #[must_use]
    pub fn with_still_services(mut self, services: VideoStillPlatformServices) -> Self {
        self.still_services = Some(services);
        self
    }

    #[must_use]
    pub fn with_interrupt_signal(mut self, signal: VideoInterruptSignal) -> Self {
        self.interrupt_signal = signal;
        self
    }

    #[must_use]
    pub fn with_audio_capture(self, service: Arc<dyn AudioCaptureService>) -> Self {
        self.encoder_port.set_audio_capture(Some(service));
        self
    }

    #[must_use]
    pub fn with_saf_storage(self, service: Arc<dyn SafStorageService>) -> Self {
        self.encoder_port.set_saf_storage(Some(service));
        self
    }

    pub fn set_audio_clock_offsets_ns(&self, own_dsp_offset_ns: i64, vendor_offset_ns: i64) {
        self.encoder_port
            .set_audio_clock_offsets_ns(own_dsp_offset_ns, vendor_offset_ns);
    }

    pub fn audio_route_status(&self) -> Option<AudioRouteStatus> {
        self.encoder_port.audio_route_status()
    }

    pub fn audio_level_snapshot(&self) -> AudioLevelSnapshot {
        self.encoder_port.audio_level_snapshot()
    }

    pub fn update_dsp_live(&self, dsp: AudioDspSettings) {
        self.encoder_port.update_dsp_live(dsp);
    }

    pub fn last_audio_summary(&self) -> Option<AudioPipelineSummary> {
        self.encoder_port.last_audio_summary()
    }

    pub fn interrupt_signal(&self) -> VideoInterruptSignal {
        self.interrupt_signal.clone()
    }

    pub fn recording_state(&self) -> RecordingState {
        self.coordinator.recording_state()
    }

    pub fn space_status(&self) -> SpaceStatus {
        self.coordinator.space_status()
    }

    pub fn space_estimate(&self) -> Option<RecordingSpaceEstimate> {
        self.coordinator.space_estimate()
    }

    pub fn telemetry(&self) -> VideoRecordingTelemetry {
        self.coordinator.telemetry()
    }

    /// Сбрасывает завершённое состояние в `Idle` перед следующей записью.
    pub fn reset_to_idle(&mut self) -> Result<(), CoordinatorError> {
        self.coordinator.reset_to_idle()
    }

    /// Запускает запись: звук старта (с учётом silent-режима), `Torch Auto` (A3), место (A4), кодер и `Attach`.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: AudioRecordingConfig,
        chain_mode: VideoProbeChainMode,
        target_override: Option<VideoOutputTarget>,
    ) -> Result<(), String> {
        self.start_with_mp4_muxer(
            profile,
            destination,
            warning_threshold,
            orientation_hint_degrees,
            audio_config,
            chain_mode,
            Mp4MuxerBackend::SystemMediaMuxer,
            target_override,
        )
    }

    /// Запускает запись с явным выбором муксера `.mp4` (`VD22`).
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_mp4_muxer(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: AudioRecordingConfig,
        chain_mode: VideoProbeChainMode,
        mp4_muxer: Mp4MuxerBackend,
        target_override: Option<VideoOutputTarget>,
    ) -> Result<(), String> {
        self.interrupt_signal.clear();
        self.encoder_port.set_next_target_override(target_override);
        // Сначала префлайт носителя и резерва места, и только при успехе звук старта -> охранник -> кодер,
        // чтобы звук старта не попадал в открываемый микрофон и не проигрывался при отказе старта.
        let budget = match self
            .coordinator
            .preflight_start(profile, &destination, warning_threshold, &audio_config)
        {
            Ok(budget) => budget,
            Err(err) => {
                self.encoder_port.set_next_target_override(None);
                return Err(err.to_string());
            }
        };
        let _ = self.shutter_sound.play_video_start_sound();
        let surface = match self.coordinator.start_preflighted(
            profile,
            destination,
            orientation_hint_degrees,
            audio_config,
            mp4_muxer,
            budget,
        ) {
            Ok(surface) => surface,
            Err(err) => {
                self.encoder_port.set_next_target_override(None);
                return Err(err.to_string());
            }
        };
        if let Some(camera) = &self.camera {
            let _ = camera.set_video_recording_activity(VideoRecordingActivity::Active);
            let policy = match self.lock_camera {
                LockCameraSetting::Off => VideoLensLockPolicy::Unlocked,
                LockCameraSetting::On => VideoLensLockPolicy::LockRearLens,
            };
            let _ = camera.set_video_lens_lock(policy);
            let prev_profile = camera.status().three_a.profile;
            // Видео-профиль 3A ограничивает выдержку длительностью кадра (`1/60 с` @ 60 fps),
            // не давая автоэкспозиции ронять частоту до 20 к/с и мазать кадры.
            if prev_profile != ThreeAProfile::Video && camera.set_three_a_profile(ThreeAProfile::Video).is_ok() {
                self.previous_three_a_profile = Some(prev_profile);
            }
        }
        let orientation_hint = VideoOrientationHint::from_degrees_cw(orientation_hint_degrees);
        let (stabilization, stab_margin_cells) = self.prepare_stabilization(profile, orientation_hint);

        let (width, height) = profile.resolution.dimensions();
        let color_mode = match profile.color {
            VideoColorProfile::Sdr8Rec709 => VideoProbeColorMode::Sdr8,
            VideoColorProfile::Hdr10Hlg => VideoProbeColorMode::Hlg10,
            VideoColorProfile::Hdr10Pq => VideoProbeColorMode::Pq10 {
                nominal_peak_nits: DEFAULT_HDR_PEAK_NITS,
            },
            VideoColorProfile::LogAcescct => VideoProbeColorMode::LogAcescct10,
        };
        let delivery = self
            .render
            .video_probe(VideoProbeCommand::Attach(VideoProbeAttachRequest {
                surface,
                extent: render_loop::viewfinder::VideoProbeTargetExtent { width, height },
                color_mode,
                fps: profile.capture_fps.as_u32(),
                chain_mode,
                stab_margin_cells,
                stabilization,
            }));
        if !matches!(delivery, ControlDelivery::Delivered) {
            self.restore_stabilization();
            self.restore_three_a_profile();
            let _ = self.coordinator.finalize_after_render_detach(
                VideoStopReason::CameraStreamError {
                    detail: format!("поток рендера не принял поверхность кодера: {delivery:?}"),
                },
                Duration::from_secs(2),
            );
            if let Some(camera) = &self.camera {
                let _ = camera.set_video_lens_lock(VideoLensLockPolicy::Unlocked);
                let _ = camera.set_video_recording_activity(VideoRecordingActivity::Inactive);
            }
            return Err(format!("не удалось подключить кодер к потоку рендера: {delivery:?}"));
        }
        self.active_extent = Some((width, height));
        self.active_orientation_degrees = u32::from(orientation_hint_degrees);
        Ok(())
    }

    /// Ставит запись на паузу и отключает отправку кадров в swapchain кодера.
    pub fn pause(&mut self) -> Result<PauseOutcome, String> {
        let outcome = self.coordinator.pause().map_err(|err| err.to_string())?;
        let delivery = self.render.video_probe(VideoProbeCommand::Pause);
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда Pause не доставлена рендеру: {delivery:?}"));
        }
        Ok(outcome)
    }

    /// Возобновляет запись со сдвигом таймштампов `CLOCK_BOOTTIME` на суммарную паузу.
    pub fn resume(&mut self) -> Result<PauseOutcome, String> {
        let outcome = self.coordinator.resume().map_err(|err| err.to_string())?;
        let paused_offset_ns = match outcome.render {
            video_output::RenderPauseDirective::Resume { paused_offset_ns } => paused_offset_ns,
            video_output::RenderPauseDirective::Pause => 0,
        };
        let delivery = self.render.video_probe(VideoProbeCommand::Resume { paused_offset_ns });
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда Resume не доставлена рендерам: {delivery:?}"));
        }
        Ok(outcome)
    }

    /// Сообщает, подключена ли к оркестратору активная камера (без раскрытия `CameraHandle` наружу).
    pub fn has_camera(&self) -> bool {
        self.camera.is_some()
    }

    /// Переключает режим фонарика видео на подключённой камере (`A1` / `VD19`).
    pub fn set_video_torch(&self, mode: camera_contract::flash::VideoTorchMode) -> Result<(), String> {
        let Some(camera) = &self.camera else {
            return Err("камера не подключена к ProductVideoRecorder".to_owned());
        };
        camera
            .set_video_torch_mode(mode)
            .map(|_| ())
            .map_err(|err| format!("не удалось переключить фонарик видео: {err:?}"))
    }

    /// Переключает экранный `View Assist` на лету без второго прохода ISP и без перезапуска кодера.
    pub fn set_view_assist(&self, mode: ViewAssistMode) -> Result<(), String> {
        let render_mode = match mode {
            ViewAssistMode::FlatLog => VideoViewAssistMode::FlatLog,
            ViewAssistMode::Rec709Preview => VideoViewAssistMode::Rec709Preview,
        };
        let delivery = self.render.video_probe(VideoProbeCommand::SetViewAssist(render_mode));
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда SetViewAssist не доставлена рендеру: {delivery:?}"));
        }
        Ok(())
    }

    /// Запускает неблокирующее фото во время записи видео (`VD19` / A1).
    pub fn trigger_video_still(
        &self,
        format: VideoStillFormatChoice,
    ) -> Result<std::sync::mpsc::Receiver<Result<VideoStillCaptureOutcome, String>>, String> {
        let Some(services) = &self.still_services else {
            return Err("сервисы сохранения видеофото не подключены".to_owned());
        };
        let Some((width, height)) = self.active_extent else {
            return Err("видеозапись неактивна".to_owned());
        };
        start_video_still(
            services,
            &self.render,
            format,
            width,
            height,
            self.active_orientation_degrees,
        )
    }

    /// Периодический опрос состояния рендера, прерываний (`A2`), здоровья кодера, места (`A4`) и тепла (`VD2`).
    pub fn poll_tick(&mut self, thermal: ThermalStatus, render_status: Option<&RenderStatus>) -> CoordinatorAction {
        if let Some(status) = render_status
            && let Some(vf) = status.backend.viewfinder.as_ref()
        {
            self.coordinator.note_render_stats(
                vf.video_probe.frames_composed,
                vf.video_probe.drops_camera_lost,
                vf.video_probe.drops_encoder_busy,
                0,
            );
            self.coordinator
                .note_front_upsampled_frames(vf.video_probe.front_upsampled_frames);
        }
        if let Some(interrupt_reason) = self.interrupt_signal.take() {
            return CoordinatorAction::NeedFinalize(interrupt_reason);
        }
        self.coordinator.poll_tick(thermal)
    }

    /// Штатно или аварийно отцепляет рендер, финализирует файл (`moov`), снимает guard и играет звук стопа.
    pub fn stop_and_finalize(
        &mut self,
        reason: VideoStopReason,
        render_status_source: &dyn RenderStatusSource,
        timeout: Duration,
    ) -> Result<VideoStopOutcome, String> {
        let cmds_before = count_render_video_cmds(render_status_source);
        if matches!(
            self.render.video_probe(VideoProbeCommand::Detach),
            ControlDelivery::Delivered
        ) {
            wait_for_render_detach(render_status_source, cmds_before, RENDER_DETACH_TIMEOUT);
        }
        self.active_extent = None;
        // Сброс look-ahead, OIS, 3A-профиля и прежнего readout выполняется СТРОГО ПОСЛЕ Detach, когда
        // очередь look-ahead уже дослала хвост кадров и вернула все RawFrameLease в пул.
        self.restore_stabilization();
        self.restore_three_a_profile();
        if let Some(camera) = &self.camera {
            let _ = camera.set_video_lens_lock(VideoLensLockPolicy::Unlocked);
            let _ = camera.set_video_recording_activity(VideoRecordingActivity::Inactive);
        }

        let phase = self
            .coordinator
            .finalize_after_render_detach(reason, timeout)
            .map_err(|err| err.to_string())?
            .clone();

        // Звук остановки играется СТРОГО ПОСЛЕ закрытия аудио/видео муксера, чтобы никогда не попасть в файл.
        let outcome = match phase {
            CoordinatorPhase::Saved(saved) => {
                let _ = self.shutter_sound.play_video_stop_sound();
                VideoStopOutcome::Saved(saved)
            }
            CoordinatorPhase::SavedWithReason { saved, reason } => {
                let _ = self.shutter_sound.play_video_stop_sound();
                VideoStopOutcome::SavedWithReason { saved, reason }
            }
            CoordinatorPhase::Failed(reason) => VideoStopOutcome::Failed(reason),
            other => VideoStopOutcome::Failed(VideoStopReason::EncoderOrMuxerError {
                detail: format!("неожиданная фаза после финализации: {other:?}"),
            }),
        };
        Ok(outcome)
    }

    fn prepare_stabilization(
        &mut self,
        profile: &ResolvedVideoProfile,
        orientation_hint: VideoOrientationHint,
    ) -> (Option<VideoStabilizationAttachConfig>, (u32, u32)) {
        let plan = VideoStabilizationPlan::from_profile(profile, self.ois_mode, orientation_hint);

        let mut restore_look_ahead = false;
        if plan.attach.is_some()
            && plan.look_ahead_frames > 0
            && let Some(control) = &self.look_ahead_control
            && control.set_video_look_ahead_frames(plan.look_ahead_frames).is_ok()
        {
            restore_look_ahead = true;
        }

        let mut restore_ois = false;
        let mut previous_stream_mode = None;
        if let Some(camera) = &self.camera {
            // Согласуем кадрирование считывания (4:3 для активной стабилизации) и частоту сенсора
            // (`profile.capture_fps`, например 30 fps для `Dual-Cam 4K30` и возврат 60 fps для `1080p60`).
            if let CameraState::Streaming { stream } = camera.status().state {
                let desired_readout = plan.preferred_readout.unwrap_or(stream.stream.readout);
                let desired_fps = TargetFrameRate::new(profile.capture_fps.as_u32())
                    .ok()
                    .unwrap_or(stream.stream.frame_rate);
                if stream.stream.readout != desired_readout || stream.stream.frame_rate != desired_fps {
                    let prev_mode = StreamMode {
                        raw_format: stream.stream.raw_format,
                        readout: stream.stream.readout,
                        frame_rate: stream.stream.frame_rate,
                    };
                    let target_mode = StreamMode {
                        readout: desired_readout,
                        frame_rate: desired_fps,
                        ..prev_mode
                    };
                    if camera.configure(target_mode).is_ok() {
                        previous_stream_mode = Some(prev_mode);
                        let _ = camera.wait_until_status(READOUT_SWITCH_TIMEOUT, |s| {
                            matches!(
                                &s.state,
                                CameraState::Streaming { stream }
                                    if stream.stream.readout == desired_readout && stream.stream.frame_rate == desired_fps
                            )
                        });
                    }
                }
            }
            if plan.attach.is_some() && camera.set_optical_stabilization(plan.optical_stabilization).is_ok() {
                restore_ois = true;
            }
        }

        if plan.attach.is_some() || restore_look_ahead || restore_ois || previous_stream_mode.is_some() {
            self.active_stab_restore = Some(ActiveStabilizationRestore {
                restore_look_ahead,
                restore_ois,
                previous_stream_mode,
            });
        }
        (plan.attach, plan.stab_margin_cells)
    }

    fn restore_stabilization(&mut self) {
        let Some(restore) = self.active_stab_restore.take() else {
            return;
        };
        if restore.restore_look_ahead
            && let Some(control) = &self.look_ahead_control
        {
            let _ = control.set_video_look_ahead_frames(0);
        }
        if let Some(camera) = &self.camera {
            if restore.restore_ois {
                let _ = camera.set_optical_stabilization(OpticalStabilizationControl::VendorDefault);
            }
            if let Some(prev_mode) = restore.previous_stream_mode
                && camera.configure(prev_mode).is_ok()
            {
                let _ = camera.wait_until_status(READOUT_SWITCH_TIMEOUT, |s| {
                    matches!(
                        &s.state,
                        CameraState::Streaming { stream }
                            if stream.stream.readout == prev_mode.readout
                                && stream.stream.frame_rate == prev_mode.frame_rate
                    )
                });
            }
        }
    }

    fn restore_three_a_profile(&mut self) {
        if let Some(prev_profile) = self.previous_three_a_profile.take()
            && let Some(camera) = &self.camera
        {
            let _ = camera.set_three_a_profile(prev_profile);
        }
    }
}

fn count_render_video_cmds(source: &dyn RenderStatusSource) -> u64 {
    match source.observe() {
        RenderObservation::Live { status, .. } => {
            let log = &status.video_probe_commands;
            log.applied + log.already_attached + log.nothing_to_detach + log.rejected + log.unsupported
        }
        RenderObservation::Unavailable { .. } => 0,
    }
}

fn wait_for_render_detach(source: &dyn RenderStatusSource, cmd_before: u64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if count_render_video_cmds(source) > cmd_before {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
}
