//! Сквозные хост-тесты аудиоконвейера (`OwnDsp`/`Vendor`), `.mov` LPCM, фоллбэков `A1`/`A3` и `VA5`.

use std::f64::consts::PI;
use std::fs::File;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use fasticamera::video_recording::ProductVideoRecorder;
use fasticamera::viewfinder_control::RenderControl;
use render_loop::viewfinder::VideoProbeChainMode;
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream, AudioInputSource,
    AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::surface::NativeSurface;
use shell_contract::video_recorder::{
    AudioPcmQueue, ForegroundMicUsage, VideoEncodedPacket, VideoOutputTarget, VideoPacketPoll, VideoPauseUpdate,
    VideoRecorderFailure, VideoRecorderRuntimeState, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec,
    VideoRecorderStats,
};
use video_contract::{
    AudioChannelLayout, AudioDspSettings, AudioFormat, AudioGainDb, AudioLimiterToggle, AudioPipelineMode,
    AudioRecordingConfig, AudioSourceKind, BitratePreset, LowSpaceWarningThreshold, PcmBitDepth, StorageDestination,
    VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    WindFilterHpf, resolve_video_profile,
};
use video_output::ClockPort;

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, fake_native_surface};

struct TempCleanup(Vec<PathBuf>);
impl Drop for TempCleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct FakeAudioPcmQueue {
    chunks: Mutex<Vec<(i64, usize)>>,
    eos_signaled: AtomicBool,
}

impl FakeAudioPcmQueue {
    fn new() -> Self {
        Self {
            chunks: Mutex::new(Vec::new()),
            eos_signaled: AtomicBool::new(false),
        }
    }
}

impl AudioPcmQueue for FakeAudioPcmQueue {
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        self.chunks.lock().unwrap().push((pts_us, pcm_i16_le.len()));
        Ok(())
    }

    fn signal_eos(&self) {
        self.eos_signaled.store(true, Ordering::SeqCst);
    }
}

struct FakeAudioCaptureService {
    usb_connected: bool,
    bluetooth_connected: bool,
    a2dp_music_active: bool,
    origin_boottime_ns: i64,
    open_calls: AtomicU64,
}

struct FakeAudioStream {
    route: AudioRouteInfo,
    encoding: AudioSampleEncoding,
    sample_rate_hz: u32,
    channel_count: u8,
    frame_cursor: u64,
    origin_boottime_ns: i64,
}

impl AudioCaptureStream for FakeAudioStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }
    fn encoding(&self) -> AudioSampleEncoding {
        self.encoding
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
        let bps = self.encoding.bytes_per_sample();
        let total_bytes = frames * usize::from(self.channel_count) * bps;
        out_bytes.clear();
        out_bytes.reserve(total_bytes);
        for f in 0..frames {
            let idx = self.frame_cursor + f as u64;
            let phase = 2.0 * PI * 1000.0 * (idx as f64) / f64::from(self.sample_rate_hz);
            let s = 0.25 * phase.sin();
            for _ in 0..self.channel_count {
                match self.encoding {
                    AudioSampleEncoding::Pcm24PackedLe => {
                        let v = (s * 8_388_608.0).round() as i32;
                        out_bytes.extend_from_slice(&v.to_le_bytes()[..3]);
                    }
                    AudioSampleEncoding::Pcm16Le => {
                        let v = (s * 32_768.0).round() as i16;
                        out_bytes.extend_from_slice(&v.to_le_bytes());
                    }
                    AudioSampleEncoding::PcmFloatLe => {
                        out_bytes.extend_from_slice(&(s as f32).to_le_bytes());
                    }
                }
            }
        }
        let chunk_boottime_ns =
            self.origin_boottime_ns + ((self.frame_cursor as i64) * 1_000_000_000 / i64::from(self.sample_rate_hz));
        self.frame_cursor += frames as u64;
        Ok(AudioReadStatus {
            frames_read: frames as u32,
            bytes_read: total_bytes,
            timestamp_boottime_ns: chunk_boottime_ns,
            timestamp_available: true,
        })
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        self.route.coexistence
    }
}

impl AudioCaptureService for FakeAudioCaptureService {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        self.open_calls.fetch_add(1, Ordering::SeqCst);
        let (actual_source, fell_back, bt_warn, dev_name) = match spec.source {
            AudioInputSource::UsbC if !self.usb_connected => {
                (AudioInputSource::BuiltIn, true, false, Some("Built-in Mic".to_owned()))
            }
            AudioInputSource::Bluetooth if !self.bluetooth_connected => {
                (AudioInputSource::BuiltIn, true, false, Some("Built-in Mic".to_owned()))
            }
            AudioInputSource::Bluetooth => (AudioInputSource::Bluetooth, false, true, Some("BT Headset".to_owned())),
            other => (other, false, false, Some("Mic".to_owned())),
        };
        let actual_backend = match spec.backend {
            shell_contract::audio_capture::AudioCaptureBackendKind::OwnUnprocessed => {
                AudioActualBackend::AAudioUnprocessed
            }
            shell_contract::audio_capture::AudioCaptureBackendKind::VendorCamcorder => {
                AudioActualBackend::AudioRecordCamcorder
            }
        };
        let encoding = if matches!(
            spec.backend,
            shell_contract::audio_capture::AudioCaptureBackendKind::OwnUnprocessed
        ) && spec.prefer_24bit
        {
            AudioSampleEncoding::Pcm24PackedLe
        } else {
            AudioSampleEncoding::Pcm16Le
        };
        Ok(Box::new(FakeAudioStream {
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source,
                actual_backend,
                device_id: if fell_back { 20 } else { 15 },
                device_name: dev_name,
                fell_back_to_built_in: fell_back,
                bluetooth_hfp_warning: bt_warn,
                coexistence: AudioPlaybackCoexistenceState {
                    a2dp_music_active: self.a2dp_music_active && !bt_warn,
                    bluetooth_sco_on: bt_warn,
                    audio_mode: 0,
                },
            },
            encoding,
            sample_rate_hz: spec.sample_rate_hz,
            channel_count: spec.channel_count,
            frame_cursor: 0,
            origin_boottime_ns: self.origin_boottime_ns,
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState {
            a2dp_music_active: self.a2dp_music_active,
            bluetooth_sco_on: false,
            audio_mode: 0,
        }
    }
}

struct FakeMovVideoRecorder {
    csd: Vec<u8>,
    frames: Vec<Vec<u8>>,
    last_aac_queue: Mutex<Option<Arc<FakeAudioPcmQueue>>>,
}

struct FakeMovVideoSession {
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

impl VideoRecorderSession for FakeMovVideoSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            None
        } else {
            self.surface_taken = true;
            Some(fake_native_surface(1))
        }
    }

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.file.take()
    }

    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        VideoRecorderRuntimeState::Running
    }

    fn poll_video_packet(&self, _timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        // Для детерминизма в тесте используется unsafe interior mutability? Лучше Mutex поверх состояния.
        unreachable!("переопределяется в MovPollState")
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        Ok(VideoRecorderStats::default())
    }

    fn abort(self: Box<Self>) {}
}

struct LockedFakeMovSession {
    inner: Mutex<FakeMovVideoSession>,
}

impl VideoRecorderSession for LockedFakeMovSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.inner.lock().unwrap().take_input_surface()
    }
    fn take_mov_output_file(&mut self) -> Option<File> {
        self.inner.lock().unwrap().take_mov_output_file()
    }
    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }
    fn poll_state(&self) -> VideoRecorderRuntimeState {
        VideoRecorderRuntimeState::Running
    }
    fn poll_video_packet(&self, _timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        let mut s = self.inner.lock().unwrap();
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
                is_keyframe: idx == 0,
                pts_us: 1_000_000 + (idx as i64) * 33_333,
                payload: s.frames[idx].clone(),
            }));
        }
        if s.eos_signaled.load(Ordering::SeqCst) && !s.sent_eos {
            s.sent_eos = true;
            return Ok(VideoPacketPoll::EndOfStream);
        }
        drop(s);
        thread::sleep(Duration::from_millis(5));
        Ok(VideoPacketPoll::Empty)
    }
    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.inner.lock().unwrap().eos_signaled.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn publish_mov_draft(&mut self, _final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        let s = self.inner.lock().unwrap();
        Ok(Some(format!("file://{}", s.path.display())))
    }
    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        Ok(VideoRecorderStats::default())
    }
    fn abort(self: Box<Self>) {}
}

struct FakeMp4ExternalSession {
    surface_taken: bool,
    queue: Arc<FakeAudioPcmQueue>,
    spec: VideoRecorderSpec,
}

impl VideoRecorderSession for FakeMp4ExternalSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            None
        } else {
            self.surface_taken = true;
            Some(fake_native_surface(2))
        }
    }
    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }
    fn poll_state(&self) -> VideoRecorderRuntimeState {
        VideoRecorderRuntimeState::Running
    }
    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        Some(Arc::clone(&self.queue) as Arc<dyn AudioPcmQueue>)
    }
    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        let chunks = self.queue.chunks.lock().unwrap();
        let bytes: usize = chunks.iter().map(|c| c.1).sum();
        Ok(VideoRecorderStats {
            media_uri: Some("content://media/external/video/media/777".to_owned()),
            file_path: match &self.spec.target {
                VideoOutputTarget::FilePath { path } => Some(path.clone()),
                VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => None,
            },
            encoded_video_frames: 30,
            encoded_audio_frames: (bytes / 4) as u64,
            reached_eos: true,
            file_size_bytes: 123_456,
            ..VideoRecorderStats::default()
        })
    }
    fn abort(self: Box<Self>) {}
}

impl VideoRecorderService for FakeMovVideoRecorder {
    fn has_audio_permission(&self) -> bool {
        true
    }
    fn request_audio_permission(&self) -> shell_contract::commands::CommandOutcome {
        shell_contract::commands::CommandOutcome::Queued
    }
    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        Ok(20 * 1024 * 1024 * 1024)
    }
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        match spec.audio {
            shell_contract::video_recorder::VideoAudioTrackSpec::ExternalMovLpcm { .. } => {
                let path = match &spec.target {
                    VideoOutputTarget::FilePath { path } => PathBuf::from(path),
                    VideoOutputTarget::MediaStore { display_name, .. }
                    | VideoOutputTarget::SafTree { display_name, .. } => std::env::temp_dir().join(display_name),
                };
                let file = File::create(&path).unwrap();
                Ok(Box::new(LockedFakeMovSession {
                    inner: Mutex::new(FakeMovVideoSession {
                        surface_taken: false,
                        file: Some(file),
                        path,
                        csd: self.csd.clone(),
                        frames: self.frames.clone(),
                        next_idx: 0,
                        sent_config: false,
                        eos_signaled: AtomicBool::new(false),
                        sent_eos: false,
                    }),
                }))
            }
            shell_contract::video_recorder::VideoAudioTrackSpec::AacExternalPcm { .. } => {
                let queue = Arc::new(FakeAudioPcmQueue::new());
                *self.last_aac_queue.lock().unwrap() = Some(Arc::clone(&queue));
                Ok(Box::new(FakeMp4ExternalSession {
                    surface_taken: false,
                    queue,
                    spec: spec.clone(),
                }))
            }
            other => Err(VideoRecorderFailure::EncoderStartFailed {
                reason: format!("ожидался ExternalMovLpcm или AacExternalPcm, получено {other:?}"),
            }),
        }
    }
    fn start_foreground_service(&self, _mic_usage: ForegroundMicUsage) -> shell_contract::commands::CommandOutcome {
        shell_contract::commands::CommandOutcome::Queued
    }
    fn stop_foreground_service(&self) -> shell_contract::commands::CommandOutcome {
        shell_contract::commands::CommandOutcome::Queued
    }
}

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn generate_test_hevc() -> (Vec<u8>, Vec<Vec<u8>>) {
    let seq = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let raw_path = std::env::temp_dir().join(format!("fasticamera_e2e_hevc_{}_{seq}.h265", std::process::id()));
    let _cleanup = TempCleanup(vec![raw_path.clone()]);
    let out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=128x96:rate=30:duration=0.2",
            "-frames:v",
            "6",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx265",
            "-g",
            "3",
            "-x265-params",
            "repeat-headers=1:log-level=none",
            raw_path.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let bitstream = std::fs::read(&raw_path).unwrap();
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
        let hdr = bitstream[s + sc];
        let nal_type = (hdr >> 1) & 0x3F;
        cur.extend_from_slice(&bitstream[s..e]);
        if nal_type < 32 {
            frames.push(std::mem::take(&mut cur));
        }
    }
    (bitstream, frames)
}

#[test]
fn owndsp_wav24_mov_pipeline_produces_valid_mov_with_va5_levels_and_ffprobe() {
    let (csd, frames) = generate_test_hevc();
    let mov_path = std::env::temp_dir().join(format!("fasticamera_e2e_wav24_{}.mov", std::process::id()));
    let _cleanup = TempCleanup(vec![mov_path.clone()]);

    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let rec_service = Arc::new(FakeMovVideoRecorder {
        csd,
        frames,
        last_aac_queue: Mutex::new(None),
    });
    let audio_capture = Arc::new(FakeAudioCaptureService {
        usb_connected: false,
        bluetooth_connected: true,
        a2dp_music_active: true,
        origin_boottime_ns: 1_000_000_000,
        open_calls: AtomicU64::new(0),
    });

    let mut recorder = ProductVideoRecorder::new(
        rec_service,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_audio_capture(audio_capture);

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );

    let audio_cfg = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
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
        .unwrap();

    // Даём потоку звука прокачать несколько чанков и замеряем живые уровни VA5.
    thread::sleep(Duration::from_millis(320));
    let va5 = recorder.audio_level_snapshot();
    assert!(
        va5.peak_dbfs()[0] > -20.0 && va5.peak_dbfs()[0] < -5.0,
        "живой синус 0.25 должен отражаться в VA5 (~-12 dBFS): {:?}",
        va5
    );

    let outcome = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, &*render, Duration::from_secs(5))
        .unwrap();
    let saved = match outcome {
        fasticamera::video_recording::VideoStopOutcome::Saved(s) => s,
        other => unreachable!("ожидался Saved, получено {other:?}"),
    };
    assert_eq!(saved.telemetry.encoded_video_frames, 6);
    let summary = recorder.last_audio_summary().expect("audio summary");
    assert!(summary.frames_written > 0);
    assert!(summary.coexistence_during.a2dp_music_active);
    assert!(!summary.coexistence_during.bluetooth_sco_on);

    let probe = Command::new("/usr/bin/ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(&mov_path)
        .output()
        .unwrap();
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
    let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let audio_s = json["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["codec_type"] == "audio")
        .unwrap();
    assert_eq!(audio_s["codec_name"], "pcm_s24le");
    assert_eq!(audio_s["sample_rate"], "48000");
}

#[test]
fn missing_usbc_mic_falls_back_to_built_in_and_bt_emits_hfp_warning() {
    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let rec_service = Arc::new(FakeMovVideoRecorder {
        csd: Vec::new(),
        frames: Vec::new(),
        last_aac_queue: Mutex::new(None),
    });
    let audio_capture = Arc::new(FakeAudioCaptureService {
        usb_connected: false,
        bluetooth_connected: true,
        a2dp_music_active: true,
        origin_boottime_ns: 1_000_000_000,
        open_calls: AtomicU64::new(0),
    });

    let mut recorder = ProductVideoRecorder::new(
        Arc::clone(&rec_service) as Arc<_>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_audio_capture(audio_capture);

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );

    // 1. A1: USB-C отключён -> откат на BuiltIn, запись стартует, A2DP музыка цела.
    let usb_cfg = AudioRecordingConfig {
        pipeline: AudioPipelineMode::Vendor,
        source: AudioSourceKind::UsbC,
        ..AudioRecordingConfig::default()
    };
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            usb_cfg,
            VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .unwrap();
    let route_a1 = recorder.audio_route_status().expect("route status A1");
    assert!(route_a1.fell_back_to_built_in);
    assert_eq!(route_a1.actual_source, AudioSourceKind::BuiltIn);
    assert!(!route_a1.bluetooth_hfp_warning);
    thread::sleep(Duration::from_millis(80));
    let _ = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, &*render, Duration::from_secs(2))
        .unwrap();
    let aac_queue = rec_service.last_aac_queue.lock().unwrap().clone().unwrap();
    assert!(aac_queue.eos_signaled.load(Ordering::SeqCst));
    let aac_chunks = aac_queue.chunks.lock().unwrap();
    assert!(!aac_chunks.is_empty());
    // Калибровка Vendor по умолчанию (-82 мс) сдвигает первый чанк с сырых 1_000_000 мкс на 918_000 мкс.
    assert_eq!(aac_chunks[0].0, 918_000);
    drop(aac_chunks);

    // 2. A3: Bluetooth-микрофон выбран и подключён -> явный флаг предупреждения HFP.
    recorder.reset_to_idle().unwrap();
    let bt_cfg = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
        source: AudioSourceKind::Bluetooth,
        dsp: AudioDspSettings {
            gain_db: AudioGainDb::default(),
            limiter: AudioLimiterToggle::On,
            wind_hpf: WindFilterHpf::Hz80,
            channels: AudioChannelLayout::Stereo,
        },
        ..AudioRecordingConfig::default()
    };
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            bt_cfg,
            VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .unwrap();
    let route_a3 = recorder.audio_route_status().expect("route status A3");
    assert!(!route_a3.fell_back_to_built_in);
    assert!(route_a3.bluetooth_hfp_warning);
    assert_eq!(route_a3.actual_source, AudioSourceKind::Bluetooth);
    let _ = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, &*render, Duration::from_secs(2))
        .unwrap();
}

#[test]
fn owndsp_mov_pads_leading_silence_when_audio_starts_after_video_origin() {
    let (csd, frames) = generate_test_hevc();
    let mov_path = std::env::temp_dir().join(format!("fasticamera_e2e_pad_mov_{}.mov", std::process::id()));
    let _cleanup = TempCleanup(vec![mov_path.clone()]);

    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let rec_service = Arc::new(FakeMovVideoRecorder {
        csd,
        frames,
        last_aac_queue: Mutex::new(None),
    });
    // Первый кадр видео в тесте имеет PTS = 1_000_000 мкс (1_000_000_000 нс);
    // аудио стартует на +25 мс позже (1_025_000_000 нс).
    let audio_capture = Arc::new(FakeAudioCaptureService {
        usb_connected: false,
        bluetooth_connected: false,
        a2dp_music_active: false,
        origin_boottime_ns: 1_025_000_000,
        open_calls: AtomicU64::new(0),
    });

    let mut recorder = ProductVideoRecorder::new(
        rec_service,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_audio_capture(audio_capture);

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );

    let audio_cfg = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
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
        .unwrap();

    // Даём потоку звука прокачать >300 мс (чтобы пройти 250 мс стартового заглушения).
    thread::sleep(Duration::from_millis(360));
    let _ = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, &*render, Duration::from_secs(5))
        .unwrap();

    let dec = Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&mov_path)
        .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "s16le", "pipe:1"])
        .output()
        .unwrap();
    assert!(dec.status.success(), "{}", String::from_utf8_lossy(&dec.stderr));
    let samples: Vec<i16> = dec
        .stdout
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let first_signal = samples
        .iter()
        .position(|&v| v.abs() >= 100)
        .expect("ожидался ненулевой синус после 25 мс паддинга + 250 мс заглушения");
    // 25 мс (1200 семплов) паддинга + 250 мс (12000 семплов) заглушения + 1 семпл перехода sin(0)->sin(w) = 13201.
    assert!(
        (13_199..=13_203).contains(&first_signal),
        "первый сигнал должен быть на 275.0 мс (~13201 семплов с точностью ±2), получено {first_signal} ({:.2} мс)",
        (first_signal as f64) / 48.0
    );
}
