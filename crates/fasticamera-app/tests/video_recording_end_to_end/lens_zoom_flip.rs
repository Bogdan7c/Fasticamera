//! Сквозные хост-тесты смены объективов, цифрового зума, переворота `back ↔ front`
//! и политики `LockCameraSetting` поверх `ProductVideoRecorder` + `camera-core` (`fake-backend`)
//! + `camera-screen` + `audio-engine` + `mp4` муксера.

use std::f64::consts::PI;
use std::fs::File;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use camera_android::BackendDiagnostics;
use camera_contract::control::CaptureIntent;
use camera_contract::fixtures::oneplus11_visible_cameras;
use camera_contract::ids::{CameraTarget, LensFacing, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_contract::zoom::{LensIntent, StandbyDemand, VideoLensLockPolicy, ZoomGesture, ZoomRatio};
use camera_core::CameraState;
use camera_core::backend::{ConfigureFailure, UnsupportedStream};
use camera_core::fake::FakeBackendControl;
use camera_core::standby_status::StandbySlotState;
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_service::CameraServices as AppCameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, start_camera};
use fasticamera::raw_stream_services::RawStreamServices;
use fasticamera::video_recording::{ProductVideoRecorder, VideoStopOutcome};
use fasticamera::viewfinder_control::RenderControl;
use render_loop::viewfinder::{
    ContinuityDiagnostics, EffectivePlacement, GpuWorkSuppression, HeadroomBenchDiagnostics, StatisticsDiagnostics,
    VideoProbeChainMode, VideoProbeSinkDiagnostics, ViewfinderColorSpace, ViewfinderCounters, ViewfinderDiagnostics,
    ViewfinderExtent, ViewfinderGpuTimes, ViewfinderPainter, ViewfinderStorage, WhiteBalanceDiagnostics,
};
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream, AudioInputSource,
    AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};
use shell_contract::commands::{CommandOutcome, ShellCommands};
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::surface::NativeSurface;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoEncodedPacket, VideoOutputTarget, VideoPacketPoll, VideoPauseUpdate, VideoRecorderFailure,
    VideoRecorderRuntimeState, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec, VideoRecorderStats,
};
use video_contract::{
    AudioDspSettings, AudioFormat, AudioRecordingConfig, AudioSourceKind, BitratePreset, LowSpaceWarningThreshold,
    PcmBitDepth, RecordingState, ResolvedVideoProfile, StorageDestination, VideoCodec, VideoColorProfile,
    VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason, resolve_video_profile,
};

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, fake_native_surface};

struct TempFileGuard(Vec<PathBuf>);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) fn start_fake_camera_streaming(fps: u32) -> (AppCameraServices, Arc<FakeBackendControl>) {
    let control = FakeBackendControl::new();
    control.set_standby_capacity(Some(1));
    control.set_cameras(oneplus11_visible_cameras());
    let camera_services = start_camera(
        &CameraConfig::default(),
        CameraBackendParts {
            factory: control.factory(),
            diagnostics: Arc::new(BackendDiagnostics::new(4)),
            raw_stream: RawStreamServices::detached(),
        },
    );
    let handle = camera_services.running().expect("engine started").handle().clone();
    handle.enter_foreground().expect("foreground");
    handle.open(CameraTarget::Role(LensRole::Wide)).expect("open wide");
    handle
        .configure(StreamMode {
            raw_format: RawFormat::Raw16,
            readout: ReadoutAspect::FourByThree,
            frame_rate: TargetFrameRate::new(fps).expect("fps"),
        })
        .expect("configure");
    handle.start_streaming(CaptureIntent::Preview).expect("start");
    let streaming = handle
        .wait_until_status(Duration::from_secs(2), |s| {
            matches!(s.state, CameraState::Streaming { .. })
        })
        .expect("must reach Streaming");
    assert_eq!(streaming.lens.active.as_ref().map(|a| a.role), Some(LensRole::Wide));
    (camera_services, control)
}

pub(super) fn video_profile(resolution: VideoResolution, fps: VideoFps) -> ResolvedVideoProfile {
    resolve_video_profile(
        &VideoProfileRequest {
            resolution,
            fps,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    )
}

static NEXT_CLIP_ID: AtomicU64 = AtomicU64::new(0);

fn generate_hevc_packets(frame_count: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
    let seq = NEXT_CLIP_ID.fetch_add(1, Ordering::Relaxed);
    let raw_path = std::env::temp_dir().join(format!("fc_lens_flip_{}_{seq}.h265", std::process::id()));
    let _cleanup = TempFileGuard(vec![raw_path.clone()]);
    let out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=128x96:rate=60:duration=1.0",
            "-frames:v",
            &frame_count.to_string(),
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx265",
            "-g",
            "6",
            "-x265-params",
            "repeat-headers=1:log-level=none",
            raw_path.to_string_lossy().as_ref(),
        ])
        .output()
        .expect("ffmpeg hevc");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let bitstream = std::fs::read(&raw_path).expect("read h265");
    let mut frames = Vec::new();
    let mut cur = Vec::new();
    let mut i = 0;
    let mut starts = Vec::new();
    while i + 4 <= bitstream.len() {
        if bitstream[i] == 0
            && bitstream[i + 1] == 0
            && (bitstream[i + 2] == 1 || (bitstream[i + 2] == 0 && bitstream[i + 3] == 1))
        {
            let sc = if bitstream[i + 2] == 1 { 3 } else { 4 };
            starts.push((i, sc));
            i += sc;
        } else {
            i += 1;
        }
    }
    for idx in 0..starts.len() {
        let (s, sc) = starts[idx];
        let e = starts.get(idx + 1).map_or(bitstream.len(), |v| v.0);
        let nal_type = (bitstream[s + sc] >> 1) & 0x3F;
        cur.extend_from_slice(&bitstream[s..e]);
        if nal_type < 32 {
            frames.push(std::mem::take(&mut cur));
        }
    }
    assert_eq!(frames.len(), frame_count);
    (bitstream, frames)
}

struct FlipAudioStream {
    route: AudioRouteInfo,
    sample_rate_hz: u32,
    channel_count: u8,
    cursor: u64,
    origin_boottime_ns: i64,
}

impl AudioCaptureStream for FlipAudioStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }
    fn encoding(&self) -> AudioSampleEncoding {
        AudioSampleEncoding::Pcm24PackedLe
    }
    fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }
    fn channel_count(&self) -> u8 {
        self.channel_count
    }
    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        thread::sleep(Duration::from_millis(8));
        let frames = 960_usize;
        out_bytes.clear();
        out_bytes.reserve(frames * usize::from(self.channel_count) * 3);
        for f in 0..frames {
            let idx = self.cursor + f as u64;
            let sample = 0.25 * (2.0 * PI * 440.0 * (idx as f64) / f64::from(self.sample_rate_hz)).sin();
            let v = (sample * 8_388_608.0).round() as i32;
            for _ in 0..self.channel_count {
                out_bytes.extend_from_slice(&v.to_le_bytes()[..3]);
            }
        }
        let ts = self.origin_boottime_ns + ((self.cursor as i64) * 1_000_000_000 / i64::from(self.sample_rate_hz));
        self.cursor += frames as u64;
        Ok(AudioReadStatus {
            frames_read: frames as u32,
            bytes_read: out_bytes.len(),
            timestamp_boottime_ns: ts,
            timestamp_available: true,
        })
    }
    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

struct FlipAudioCapture {
    origin_boottime_ns: i64,
}

impl AudioCaptureService for FlipAudioCapture {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        Ok(Box::new(FlipAudioStream {
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source: AudioInputSource::BuiltIn,
                actual_backend: AudioActualBackend::AAudioUnprocessed,
                device_id: 1,
                device_name: Some("Built-in Mic".to_owned()),
                fell_back_to_built_in: false,
                bluetooth_hfp_warning: false,
                coexistence: AudioPlaybackCoexistenceState::default(),
            },
            sample_rate_hz: spec.sample_rate_hz,
            channel_count: spec.channel_count,
            cursor: 0,
            origin_boottime_ns: self.origin_boottime_ns,
        }))
    }
    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

struct FlipMovSessionState {
    surface_taken: bool,
    file: Option<File>,
    path: PathBuf,
    csd: Vec<u8>,
    frames: Vec<Vec<u8>>,
    next_idx: usize,
    sent_config: bool,
    eos_signaled: AtomicBool,
    sent_eos: bool,
}

struct LockedFlipMovSession(Mutex<FlipMovSessionState>);

impl VideoRecorderSession for LockedFlipMovSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        let mut s = self.0.lock().unwrap();
        if s.surface_taken {
            None
        } else {
            s.surface_taken = true;
            Some(fake_native_surface(10))
        }
    }
    fn take_mov_output_file(&mut self) -> Option<File> {
        self.0.lock().unwrap().file.take()
    }
    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }
    fn poll_state(&self) -> VideoRecorderRuntimeState {
        VideoRecorderRuntimeState::Running
    }
    fn poll_video_packet(&self, _timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        let mut s = self.0.lock().unwrap();
        if !s.sent_config {
            s.sent_config = true;
            return Ok(VideoPacketPoll::Packet(VideoEncodedPacket {
                is_config: true,
                is_keyframe: false,
                pts_us: 0,
                payload: s.csd.clone(),
            }));
        }
        if s.next_idx < s.frames.len() {
            let idx = s.next_idx;
            s.next_idx += 1;
            return Ok(VideoPacketPoll::Packet(VideoEncodedPacket {
                is_config: false,
                is_keyframe: idx.is_multiple_of(6),
                pts_us: 1_000_000 + (idx as i64) * 16_667,
                payload: s.frames[idx].clone(),
            }));
        }
        if s.eos_signaled.load(Ordering::SeqCst) && !s.sent_eos {
            s.sent_eos = true;
            return Ok(VideoPacketPoll::EndOfStream);
        }
        drop(s);
        thread::sleep(Duration::from_millis(4));
        Ok(VideoPacketPoll::Empty)
    }
    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.0.lock().unwrap().eos_signaled.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn publish_mov_draft(&mut self, _bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        Ok(Some(format!("file://{}", self.0.lock().unwrap().path.display())))
    }
    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        Ok(VideoRecorderStats::default())
    }
    fn abort(self: Box<Self>) {}
}

struct FlipMovRecorderService {
    csd: Vec<u8>,
    frames: Vec<Vec<u8>>,
}

impl VideoRecorderService for FlipMovRecorderService {
    fn has_audio_permission(&self) -> bool {
        true
    }
    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        Ok(20 * 1024 * 1024 * 1024)
    }
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        let VideoOutputTarget::FilePath { path } = &spec.target else {
            return Err(VideoRecorderFailure::EncoderStartFailed {
                reason: "ожидался FilePath".to_owned(),
            });
        };
        let path_buf = PathBuf::from(path);
        let file = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path_buf)
            .expect("create mov");
        Ok(Box::new(LockedFlipMovSession(Mutex::new(FlipMovSessionState {
            surface_taken: false,
            file: Some(file),
            path: path_buf,
            csd: self.csd.clone(),
            frames: self.frames.clone(),
            next_idx: 0,
            sent_config: false,
            eos_signaled: AtomicBool::new(false),
            sent_eos: false,
        }))))
    }
    fn start_foreground_service(&self, _mic_usage: ForegroundMicUsage) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn stop_foreground_service(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

#[test]
fn recording_warm_standby_zoom_and_digital_crop_promotes_without_reopen() {
    let (camera_services, control) = start_fake_camera_streaming(60);
    let camera = camera_services.running().expect("running").handle().clone();

    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(super::fakes::RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));

    let mut recorder = ProductVideoRecorder::new(
        bridge,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        clock,
    )
    .with_camera(camera.clone());

    let profile = video_profile(VideoResolution::Uhd4K, VideoFps::Fps60);
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("start recording");
    assert_eq!(recorder.recording_state(), RecordingState::Recording);

    let wait = Duration::from_secs(2);
    let active_status = camera.status();
    assert_eq!(active_status.lens.video_lens_lock, VideoLensLockPolicy::Unlocked);
    assert!(!active_status.lens.rear_lens_locked);

    // 1. Запрос тёплой второй камеры при разблокированной записи -> standby на ultra_wide готов.
    camera_services.lens_intents().publish(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::ONE,
        gesture: ZoomGesture::Continuous,
        standby: StandbyDemand::KeepNeighbourWarm,
    });
    let warming = camera
        .wait_until_status(wait, |s| {
            s.lens
                .standby
                .slots
                .iter()
                .any(|slot| matches!(slot.state, StandbySlotState::Warming | StandbySlotState::Ready))
        })
        .expect("standby must start warming during unlocked recording");
    let _ = control.complete_standby_frames(warming.lens.standby.slots[0].slot);
    let warm_status = camera
        .wait_until_status(wait, |s| {
            s.lens
                .standby
                .slots
                .iter()
                .any(|slot| matches!(slot.state, StandbySlotState::Ready))
        })
        .expect("standby must become Ready during unlocked recording");
    assert_eq!(
        warm_status
            .lens
            .standby
            .slots
            .iter()
            .find_map(|slot| slot.camera.as_ref().map(|c| c.as_str())),
        Some("3")
    );

    // 2. Переключение на 0.6× -> тёплое повышение (`standby.counters.promotions`), без холодного переоткрытия.
    camera_services.lens_intents().publish(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::new(0.6).expect("0.6x"),
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::NotNeeded,
    });
    let uw = camera
        .wait_until_status(wait, |s| {
            s.lens.active.as_ref().map(|a| a.role) == Some(LensRole::UltraWide)
        })
        .expect("switch to UltraWide");
    assert!(
        uw.lens.standby.counters.promotions >= 1,
        "{:?}",
        uw.lens.standby.counters
    );

    // 3. Возврат на 1× и цифровой зум 2× -> 4× на основной.
    for z in [1.0_f32, 2.0, 4.0] {
        camera_services.lens_intents().publish(LensIntent {
            facing: LensFacing::Back,
            ratio: ZoomRatio::new(z).expect("z"),
            gesture: ZoomGesture::Continuous,
            standby: StandbyDemand::NotNeeded,
        });
    }
    let wide = camera
        .wait_until_status(wait, |s| s.lens.active.as_ref().map(|a| a.role) == Some(LensRole::Wide))
        .expect("back on Wide");
    assert_eq!(wide.lens.active.as_ref().map(|a| a.role), Some(LensRole::Wide));

    let stop = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(2))
        .expect("finalize");
    assert!(matches!(stop, VideoStopOutcome::Saved(_)));
}

#[test]
fn recording_in_file_back_to_front_flip_keeps_audio_video_sync_and_restores_60fps() {
    let (camera_services, control) = start_fake_camera_streaming(60);
    let camera = camera_services.running().expect("running").handle().clone();

    let (csd, frames) = generate_hevc_packets(36);
    let mov_path = std::env::temp_dir().join(format!("fc_lens_flip_av_{}.mov", std::process::id()));
    let _cleanup = TempFileGuard(vec![mov_path.clone()]);

    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let rec_service = Arc::new(FlipMovRecorderService { csd, frames });
    let audio_capture = Arc::new(FlipAudioCapture {
        origin_boottime_ns: 1_000_000_000,
    });

    let mut recorder = ProductVideoRecorder::new(
        rec_service,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        clock,
    )
    .with_camera(camera.clone())
    .with_audio_capture(audio_capture);

    let profile = video_profile(VideoResolution::P1080, VideoFps::Fps60);
    let audio_cfg = AudioRecordingConfig {
        pipeline: video_contract::AudioPipelineMode::OwnDsp,
        format: AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        },
        source: AudioSourceKind::BuiltIn,
        dsp: AudioDspSettings::default(),
    };
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            audio_cfg,
            VideoProbeChainMode::UnifiedVideoIsp,
            Some(VideoOutputTarget::FilePath {
                path: mov_path.to_string_lossy().into_owned(),
            }),
        )
        .expect("start mov recording");

    let wait = Duration::from_secs(2);
    // 1. Готовим отказ 60 fps на фронталке: переключение back(60) -> front честно опускается на 30 fps (`VD3`).
    control.push_configure_failure(ConfigureFailure::Unsupported(
        UnsupportedStream::FrameRateNotAchievable {
            requested: TargetFrameRate::new(60).expect("60"),
        },
    ));
    camera_services.lens_intents().publish(LensIntent {
        facing: LensFacing::Front,
        ratio: ZoomRatio::ONE,
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::NotNeeded,
    });
    let front_status = camera
        .wait_until_status(
            wait,
            |s| matches!(&s.state, CameraState::Streaming { stream } if stream.stream.camera.as_str() == "1"),
        )
        .expect("switched to front");
    assert_eq!(
        front_status.lens.active.as_ref().map(|a| a.facing),
        Some(LensFacing::Front)
    );
    if let CameraState::Streaming { stream } = &front_status.state {
        assert_eq!(
            stream.stream.frame_rate.frames_per_second(),
            30,
            "front must fallback to 30 fps"
        );
    }

    // Симулируем телеметрию дотягивания фронтальных 30->60 fps из рендера и даём аудио пойти непрерывно.
    thread::sleep(Duration::from_millis(300));
    let mut render_snapshot = render.status.lock().unwrap().clone();
    render_snapshot.backend.viewfinder = Some(ViewfinderDiagnostics {
        painter: ViewfinderPainter::Isp,
        mosaic_path: Default::default(),
        preview_scale: Default::default(),
        denoise: Default::default(),
        placement: EffectivePlacement::Configured(render_loop::config::ViewfinderPlacement::default()),
        stages: Default::default(),
        look: Arc::new(look_contract::LookSettings::NEUTRAL),
        tone_base: look_contract::ToneBaseModel::Agx,
        scopes: Default::default(),
        gpu_work_suppression: GpuWorkSuppression::NONE,
        pipeline_variants: Default::default(),
        display_color_space: Some(ViewfinderColorSpace::DisplayP3),
        storage: Some(ViewfinderStorage::TenBitUnorm),
        output_extent: Some(ViewfinderExtent {
            width: 1920,
            height: 1080,
        }),
        gpu_time: ViewfinderGpuTimes::default(),
        counters: ViewfinderCounters::default(),
        headroom: HeadroomBenchDiagnostics::default(),
        white_balance: WhiteBalanceDiagnostics::idle(),
        auto_exposure: None,
        statistics: Some(StatisticsDiagnostics {
            every_n_frames: 1,
            requested: 0,
            skipped_by_period: 0,
        }),
        ui_overlay: Default::default(),
        continuity: ContinuityDiagnostics::default(),
        video_probe: VideoProbeSinkDiagnostics {
            frames_composed: 36,
            front_upsampled_frames: 14,
            held_transition_frames: 8,
            ..VideoProbeSinkDiagnostics::default()
        },
    });
    let _ = recorder.poll_tick(ThermalStatus::None, Some(&render_snapshot));

    // 2. Возврат на заднюю камеру возвращает честные 60 fps в том же открытом файле.
    camera_services.lens_intents().publish(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::ONE,
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::NotNeeded,
    });
    let back_status = camera
        .wait_until_status(
            wait,
            |s| matches!(&s.state, CameraState::Streaming { stream } if stream.stream.camera.as_str() == "2"),
        )
        .expect("returned to back");
    if let CameraState::Streaming { stream } = &back_status.state {
        assert_eq!(
            stream.stream.frame_rate.frames_per_second(),
            60,
            "back must restore 60 fps"
        );
    }

    thread::sleep(Duration::from_millis(250));
    let outcome = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, &*render, Duration::from_secs(5))
        .expect("finalize");
    let saved = match outcome {
        VideoStopOutcome::Saved(s) => s,
        other => unreachable!("ожидали Saved, получено {other:?}"),
    };
    assert_eq!(saved.telemetry.front_upsampled_frames, 14);
    assert_eq!(saved.telemetry.encoded_video_frames, 36);

    // Проверяем единый MOV через ffprobe: обе дорожки присутствуют, PTS видео строго монотонен.
    let probe = Command::new("/usr/bin/ffprobe")
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
        .arg(&mov_path)
        .output()
        .expect("ffprobe");
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
    let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = json["streams"].as_array().unwrap();
    assert!(streams.iter().any(|s| s["codec_type"] == "video"));
    assert!(streams.iter().any(|s| s["codec_type"] == "audio"));

    let pkt_probe = Command::new("/usr/bin/ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_packets",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "csv=p=0",
        ])
        .arg(&mov_path)
        .output()
        .expect("ffprobe packets");
    let pts_list: Vec<f64> = String::from_utf8_lossy(&pkt_probe.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<f64>().ok())
        .collect();
    assert_eq!(pts_list.len(), 36);
    assert!(
        pts_list.windows(2).all(|w| w[1] > w[0]),
        "видео PTS не монотонен: {pts_list:?}"
    );
}
