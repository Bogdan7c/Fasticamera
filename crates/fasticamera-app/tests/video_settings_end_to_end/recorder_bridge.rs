//! Платформенный видеорекордер стенда: ведёт журнал открытий кодера (план записи глазами платформы) и отдаёт
//! сессии нужного вида под запрошенный звук.
//!
//! * Системные сессии (`Aac` / `AacExternalPcm` / без звука) — обычная [`FakeRecorderSession`] из общих фейков.
//! * Сессии Rust-муксера (`.mov` с LPCM и Rust-`.mp4` с AAC) — [`RustMuxFakeSession`] с НАСТОЯЩИМИ закодированными
//!   пакетами HEVC/AAC: продуктовый муксер пишет на диск настоящий файл, который тест потом вскрывает `ffprobe`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use shell_contract::commands::CommandOutcome;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoAudioTrackSpec, VideoOutputTarget, VideoRecorderFailure, VideoRecorderService,
    VideoRecorderSession, VideoRecorderSpec,
};

use super::fakes::{FakeShellPlatform, RecordingPlatformBridge};
use super::storage_fakes::{GeneratedMedia, RustMuxFakeSession, generate_hevc_and_aac};

/// Тестовые пакеты генерируются `ffmpeg` один раз на весь тестовый бинарь.
fn generated_media() -> &'static GeneratedMedia {
    static MEDIA: OnceLock<GeneratedMedia> = OnceLock::new();
    MEDIA.get_or_init(generate_hevc_and_aac)
}

static NEXT_OUTPUT_ID: AtomicU64 = AtomicU64::new(0);

pub struct PlanRecorderBridge {
    platform: Arc<FakeShellPlatform>,
    /// Файлы, которые писал Rust-муксер, по порядку открытий.
    rust_outputs: Mutex<Vec<PathBuf>>,
}

impl PlanRecorderBridge {
    pub fn new(platform: Arc<FakeShellPlatform>) -> Self {
        Self {
            platform,
            rust_outputs: Mutex::new(Vec::new()),
        }
    }

    /// Сколько роликов открыл Rust-муксер.
    pub fn rust_output_count(&self) -> usize {
        self.rust_outputs.lock().unwrap().len()
    }

    /// Файл последнего ролика, записанного Rust-муксером.
    pub fn last_rust_output(&self) -> Option<PathBuf> {
        self.rust_outputs.lock().unwrap().last().cloned()
    }

    /// Куда Rust-муксер пишет ролик: имя берётся из цели записи, каталог — временный.
    fn rust_output_path(spec: &VideoRecorderSpec) -> PathBuf {
        let display_name = match &spec.target {
            VideoOutputTarget::FilePath { path } => return PathBuf::from(path),
            VideoOutputTarget::MediaStore { display_name, .. } | VideoOutputTarget::SafTree { display_name, .. } => {
                display_name.clone()
            }
        };
        let id = NEXT_OUTPUT_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("fasticamera_w7_{}_{id}_{display_name}", std::process::id()))
    }
}

impl VideoRecorderService for PlanRecorderBridge {
    fn has_audio_permission(&self) -> bool {
        self.platform.has_audio_permission()
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        self.platform.request_audio_permission()
    }

    fn available_space_bytes(&self, target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        self.platform.available_space_bytes(target)
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        match spec.audio {
            VideoAudioTrackSpec::ExternalMovLpcm { .. } | VideoAudioTrackSpec::ExternalRustMp4Aac { .. } => {
                // Журнал и подготовленный отказ открытия — общие с обычными сессиями.
                self.platform.note_open(spec)?;
                let media = generated_media();
                let is_rust_mp4 = matches!(spec.audio, VideoAudioTrackSpec::ExternalRustMp4Aac { .. });
                let path = Self::rust_output_path(spec);
                self.rust_outputs.lock().unwrap().push(path.clone());
                Ok(Box::new(RustMuxFakeSession::new(
                    path,
                    media.video_csd.clone(),
                    media.video_frames.clone(),
                    is_rust_mp4.then(|| media.aac_csd.clone()),
                    if is_rust_mp4 {
                        media.aac_frames.clone()
                    } else {
                        Vec::new()
                    },
                )))
            }
            VideoAudioTrackSpec::Disabled
            | VideoAudioTrackSpec::Aac { .. }
            | VideoAudioTrackSpec::AacExternalPcm { .. } => {
                RecordingPlatformBridge(Arc::clone(&self.platform)).open(spec)
            }
        }
    }

    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        self.platform.start_foreground_service(mic_usage)
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        self.platform.stop_foreground_service()
    }
}
