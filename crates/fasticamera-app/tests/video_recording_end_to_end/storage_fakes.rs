//! Локальные заглушки и генератор тестовых HEVC/AAC-потоков для сквозных тестов сессии 05.

use std::collections::VecDeque;
use std::fs::File;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream, AudioInputSource,
    AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};
use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickRequest, SafStorageService, SafVolumeExpectation,
};
use shell_contract::surface::NativeSurface;
use shell_contract::video_recorder::{
    AudioEncodedPacket, AudioPacketPoll, AudioPcmQueue, ForegroundMicUsage, VideoAudioTrackSpec, VideoEncodedPacket,
    VideoOutputTarget, VideoPacketPoll, VideoPauseUpdate, VideoRecorderFailure, VideoRecorderRuntimeState,
    VideoRecorderService, VideoRecorderSession, VideoRecorderSpec, VideoRecorderStats,
};

use super::fakes::fake_native_surface;

pub(super) const TEST_USB_TREE_URI: &str = "content://com.android.externalstorage.documents/tree/4E21-0000%3ADCIM";
pub(super) const TEST_CUSTOM_SAF_URI: &str =
    "content://com.android.externalstorage.documents/tree/primary%3AMovies%2FFasti";

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_tmp_seq() -> u64 {
    NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(super) struct TempCleanup(pub(super) Vec<PathBuf>);
impl Drop for TempCleanup {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) struct FakeSafStorageService {
    pub(super) probe: Mutex<SafDirectoryProbe>,
    pub(super) persisted: Mutex<Vec<PersistedSafTree>>,
    pub(super) inspect_calls: AtomicU64,
}

impl FakeSafStorageService {
    pub(super) fn new(probe: SafDirectoryProbe) -> Self {
        Self {
            probe: Mutex::new(probe),
            persisted: Mutex::new(Vec::new()),
            inspect_calls: AtomicU64::new(0),
        }
    }

    pub(super) fn set_probe(&self, next: SafDirectoryProbe) {
        *self.probe.lock().unwrap() = next;
    }
}

impl SafStorageService for FakeSafStorageService {
    fn request_directory_tree(&self, _request: &SafPickRequest) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn inspect_directory_tree(&self, _tree_uri: &str, _expectation: SafVolumeExpectation) -> SafDirectoryProbe {
        self.inspect_calls.fetch_add(1, Ordering::SeqCst);
        self.probe.lock().unwrap().clone()
    }

    fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
        self.persisted.lock().unwrap().clone()
    }

    fn release_persisted_grant(&self, _tree_uri: &str) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

struct FakeSilentAudioStream {
    route: AudioRouteInfo,
    sample_rate_hz: u32,
    channel_count: u8,
    origin_boottime_ns: i64,
    frame_cursor: u64,
}

impl AudioCaptureStream for FakeSilentAudioStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }

    fn encoding(&self) -> AudioSampleEncoding {
        AudioSampleEncoding::Pcm16Le
    }

    fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    fn channel_count(&self) -> u8 {
        self.channel_count
    }

    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        std::thread::sleep(Duration::from_millis(4));
        let frames = 960_usize;
        let total_bytes = frames * usize::from(self.channel_count) * 2;
        out_bytes.clear();
        out_bytes.reserve(total_bytes);
        for f in 0..frames {
            let idx = self.frame_cursor + f as u64;
            let phase = 2.0 * std::f64::consts::PI * 440.0 * (idx as f64) / f64::from(self.sample_rate_hz);
            let sample = (phase.sin() * 4_000.0) as i16;
            for _ in 0..self.channel_count {
                out_bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let ts =
            self.origin_boottime_ns + ((self.frame_cursor as i64) * 1_000_000_000 / i64::from(self.sample_rate_hz));
        self.frame_cursor += frames as u64;
        Ok(AudioReadStatus {
            frames_read: frames as u32,
            bytes_read: total_bytes,
            timestamp_boottime_ns: ts,
            timestamp_available: true,
        })
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

pub(super) struct FakeSimpleAudioCapture {
    pub(super) origin_boottime_ns: i64,
}

impl AudioCaptureService for FakeSimpleAudioCapture {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        Ok(Box::new(FakeSilentAudioStream {
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source: AudioInputSource::BuiltIn,
                actual_backend: AudioActualBackend::AAudioUnprocessed,
                device_id: 15,
                device_name: Some("Built-in Mic".to_owned()),
                fell_back_to_built_in: false,
                bluetooth_hfp_warning: false,
                coexistence: AudioPlaybackCoexistenceState::default(),
            },
            sample_rate_hz: spec.sample_rate_hz,
            channel_count: spec.channel_count,
            origin_boottime_ns: self.origin_boottime_ns,
            frame_cursor: 0,
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

pub(super) struct StubPcmQueue;
impl AudioPcmQueue for StubPcmQueue {
    fn queue_pcm(&self, _pcm_i16_le: &[u8], _pts_us: i64) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }
    fn signal_eos(&self) {}
}

pub(super) struct RustMuxFakeSession {
    surface_taken: bool,
    output_file: Option<File>,
    output_path: PathBuf,
    video_queue: Mutex<VecDeque<VideoPacketPoll>>,
    audio_queue: Mutex<VecDeque<AudioPacketPoll>>,
    runtime_state: Mutex<VideoRecorderRuntimeState>,
    eos_signaled: AtomicBool,
    pcm_queue: Arc<StubPcmQueue>,
}

impl RustMuxFakeSession {
    pub(super) fn new(
        output_path: PathBuf,
        video_csd: Vec<u8>,
        video_frames: Vec<Vec<u8>>,
        audio_csd: Option<Vec<u8>>,
        aac_frames: Vec<Vec<u8>>,
    ) -> Self {
        let mut vq = VecDeque::new();
        vq.push_back(VideoPacketPoll::Packet(VideoEncodedPacket {
            is_config: true,
            is_keyframe: false,
            pts_us: 0,
            payload: video_csd,
        }));
        for (i, frame) in video_frames.into_iter().enumerate() {
            vq.push_back(VideoPacketPoll::Packet(VideoEncodedPacket {
                is_config: false,
                is_keyframe: i % 3 == 0,
                pts_us: 1_000_000 + (i as i64) * 33_333,
                payload: frame,
            }));
        }

        let mut aq = VecDeque::new();
        if let Some(asc) = audio_csd {
            aq.push_back(AudioPacketPoll::Packet(AudioEncodedPacket {
                is_config: true,
                pts_us: 0,
                sample_count: 0,
                payload: asc,
            }));
        }
        for (i, frame) in aac_frames.into_iter().enumerate() {
            let pts_us = 1_000_000 + 33_333 + ((i as i64) * 1024 * 1_000_000) / 48_000;
            aq.push_back(AudioPacketPoll::Packet(AudioEncodedPacket {
                is_config: false,
                pts_us,
                sample_count: 1024,
                payload: frame,
            }));
        }

        let file = File::create(&output_path).unwrap();
        Self {
            surface_taken: false,
            output_file: Some(file),
            output_path,
            video_queue: Mutex::new(vq),
            audio_queue: Mutex::new(aq),
            runtime_state: Mutex::new(VideoRecorderRuntimeState::Running),
            eos_signaled: AtomicBool::new(false),
            pcm_queue: Arc::new(StubPcmQueue),
        }
    }
}

impl VideoRecorderSession for RustMuxFakeSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            None
        } else {
            self.surface_taken = true;
            Some(fake_native_surface(1))
        }
    }

    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        self.runtime_state.lock().unwrap().clone()
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        unreachable!("Rust-муксер использует take_mov_output_file + publish_mov_draft")
    }

    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        Some(Arc::clone(&self.pcm_queue) as Arc<dyn AudioPcmQueue>)
    }

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.output_file.take()
    }

    fn poll_video_packet(&self, timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        if let Some(item) = self.video_queue.lock().unwrap().pop_front() {
            return Ok(item);
        }
        if self.eos_signaled.load(Ordering::Acquire) {
            return Ok(VideoPacketPoll::EndOfStream);
        }
        std::thread::sleep(timeout.min(Duration::from_millis(2)));
        Ok(VideoPacketPoll::Empty)
    }

    fn poll_audio_packet(&self, _timeout: Duration) -> Result<AudioPacketPoll, VideoRecorderFailure> {
        if let Some(item) = self.audio_queue.lock().unwrap().pop_front() {
            return Ok(item);
        }
        if self.eos_signaled.load(Ordering::Acquire) {
            return Ok(AudioPacketPoll::EndOfStream);
        }
        Ok(AudioPacketPoll::Empty)
    }

    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.eos_signaled.store(true, Ordering::Release);
        Ok(())
    }

    fn publish_mov_draft(&mut self, _final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        Ok(Some(format!("file://{}", self.output_path.display())))
    }

    fn abort(self: Box<Self>) {}
}

struct FakeSystemRecorderSession {
    spec: VideoRecorderSpec,
    surface_taken: bool,
    runtime_state: Mutex<VideoRecorderRuntimeState>,
    pcm_queue: Arc<StubPcmQueue>,
}

impl VideoRecorderSession for FakeSystemRecorderSession {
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
        self.runtime_state.lock().unwrap().clone()
    }
    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        Some(Arc::clone(&self.pcm_queue) as Arc<dyn AudioPcmQueue>)
    }
    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        let uri = match &self.spec.target {
            VideoOutputTarget::SafTree {
                tree_uri, display_name, ..
            } => format!("{tree_uri}%2F{display_name}"),
            VideoOutputTarget::MediaStore { .. } => "content://media/external/video/media/951".to_owned(),
            VideoOutputTarget::FilePath { path } => format!("file://{path}"),
        };
        Ok(VideoRecorderStats {
            media_uri: Some(uri),
            encoded_video_frames: 60,
            encoded_audio_frames: 45,
            reached_eos: true,
            file_size_bytes: 2_097_152,
            ..VideoRecorderStats::default()
        })
    }
    fn abort(self: Box<Self>) {}
}

pub(super) struct DualMuxFakeRecorderService {
    saf_storage: Arc<FakeSafStorageService>,
    pub(super) opened_specs: Mutex<Vec<VideoRecorderSpec>>,
    rust_output_path: PathBuf,
    pub(super) video_csd: Vec<u8>,
    pub(super) video_frames: Vec<Vec<u8>>,
    pub(super) aac_csd: Option<Vec<u8>>,
    pub(super) aac_frames: Vec<Vec<u8>>,
}

impl DualMuxFakeRecorderService {
    pub(super) fn new(saf_storage: Arc<FakeSafStorageService>, rust_output_path: PathBuf) -> Self {
        Self {
            saf_storage,
            opened_specs: Mutex::new(Vec::new()),
            rust_output_path,
            video_csd: Vec::new(),
            video_frames: Vec::new(),
            aac_csd: None,
            aac_frames: Vec::new(),
        }
    }
}

impl VideoRecorderService for DualMuxFakeRecorderService {
    fn has_audio_permission(&self) -> bool {
        true
    }
    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        match self.saf_storage.probe.lock().unwrap().clone() {
            SafDirectoryProbe::Ready { free_bytes, .. } => Ok(free_bytes),
            SafDirectoryProbe::VolumeDisconnected { reason } => Err(VideoRecorderFailure::UsbDisconnected { reason }),
            SafDirectoryProbe::PermissionMissing => Err(VideoRecorderFailure::UsbDisconnected {
                reason: "нет разрешения SAF".to_owned(),
            }),
            SafDirectoryProbe::NotDirectory { reason } | SafDirectoryProbe::Unavailable { reason } => {
                Err(VideoRecorderFailure::SafFolderUnavailable { reason })
            }
        }
    }
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        self.opened_specs.lock().unwrap().push(spec.clone());
        match spec.audio {
            VideoAudioTrackSpec::ExternalMovLpcm { .. } | VideoAudioTrackSpec::ExternalRustMp4Aac { .. } => {
                Ok(Box::new(RustMuxFakeSession::new(
                    self.rust_output_path.clone(),
                    self.video_csd.clone(),
                    self.video_frames.clone(),
                    self.aac_csd.clone(),
                    self.aac_frames.clone(),
                )))
            }
            _ => Ok(Box::new(FakeSystemRecorderSession {
                spec: spec.clone(),
                surface_taken: false,
                runtime_state: Mutex::new(VideoRecorderRuntimeState::Running),
                pcm_queue: Arc::new(StubPcmQueue),
            })),
        }
    }
    fn start_foreground_service(&self, _mic_usage: ForegroundMicUsage) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn stop_foreground_service(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

pub(super) struct GeneratedMedia {
    pub(super) video_csd: Vec<u8>,
    pub(super) video_frames: Vec<Vec<u8>>,
    pub(super) aac_csd: Vec<u8>,
    pub(super) aac_frames: Vec<Vec<u8>>,
}

pub(super) fn generate_hevc_and_aac() -> GeneratedMedia {
    let seq = next_tmp_seq();
    let h265_path = std::env::temp_dir().join(format!("fasticamera_s05_{}_{seq}.h265", std::process::id()));
    let adts_path = std::env::temp_dir().join(format!("fasticamera_s05_{}_{seq}.aac", std::process::id()));
    let _cleanup = TempCleanup(vec![h265_path.clone(), adts_path.clone()]);

    let v_out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=128x96:rate=30:duration=0.35",
            "-frames:v",
            "9",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx265",
            "-g",
            "3",
            "-x265-params",
            "repeat-headers=1:log-level=none",
            h265_path.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert!(v_out.status.success(), "{}", String::from_utf8_lossy(&v_out.stderr));
    let bitstream = std::fs::read(&h265_path).unwrap();
    let mut starts = Vec::new();
    let mut i = 0;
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
    let mut video_frames = Vec::new();
    let mut cur = Vec::new();
    for idx in 0..starts.len() {
        let (s, sc) = starts[idx];
        let e = starts.get(idx + 1).map_or(bitstream.len(), |v| v.0);
        let nal_type = (bitstream[s + sc] >> 1) & 0x3F;
        cur.extend_from_slice(&bitstream[s..e]);
        if nal_type < 32 {
            video_frames.push(std::mem::take(&mut cur));
        }
    }
    assert!(video_frames.len() >= 6);
    let video_csd = video_frames[0].clone();

    let a_out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=660:sample_rate=48000:duration=0.35",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-f",
            "adts",
            adts_path.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert!(a_out.status.success(), "{}", String::from_utf8_lossy(&a_out.stderr));
    let adts = std::fs::read(&adts_path).unwrap();
    let mut aac_frames = Vec::new();
    let mut off = 0;
    while off + 7 <= adts.len() {
        assert_eq!(adts[off], 0xFF);
        assert_eq!(adts[off + 1] & 0xF0, 0xF0);
        let frame_len = (((adts[off + 3] as usize) & 0x03) << 11)
            | ((adts[off + 4] as usize) << 3)
            | (((adts[off + 5] as usize) & 0xE0) >> 5);
        assert!(frame_len >= 7 && off + frame_len <= adts.len());
        aac_frames.push(adts[off + 7..off + frame_len].to_vec());
        off += frame_len;
    }
    assert!(aac_frames.len() >= 8);
    let asc = video_output::build_aac_lc_audio_specific_config(48_000, 2).unwrap();
    GeneratedMedia {
        video_csd,
        video_frames,
        aac_csd: asc.to_vec(),
        aac_frames,
    }
}
