//! Видеорекордер ПК-платформы: подставной кодер, а файл `.mov` пишет муксер ПРОДУКТА.
//!
//! Что подменено: «железный» кодер. Вместо `MediaCodec` сессия раз в кадр выдаёт заранее собранный настоящий HEVC
//! (клип `ffmpeg` по кругу, каждый круг начинается с ключевого кадра) с меткой «сейчас» на часах BOOTTIME и отдаёт
//! выходной файл. Что настоящее: всё остальное — рекордер продукта, поток `fasticamera-video-mux`,
//! `QuickTimeMovMuxer`, запись пакетов в журнал и закрытие файла. Поэтому файл на диске — результат работы продукта.
//!
//! Входная поверхность кодера — безэкранная: рендер строит на ней свою цель, как на телефоне строит на `Surface`
//! кодера; пикселей кодер не читает (их «кодирует» клип).

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use shell_contract::commands::CommandOutcome;
use shell_contract::surface::NativeSurface;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoAudioTrackSpec, VideoEncodedPacket, VideoOutputTarget, VideoPacketPoll, VideoPauseUpdate,
    VideoRecorderFailure, VideoRecorderRuntimeState, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec,
    VideoRecorderStats,
};

use super::headless_surface::headless_surface;
use super::hevc::HevcClip;

/// Период пакетов кодера: частота файла плана (30 к/с).
const PACKET_PERIOD: Duration = Duration::from_millis(33);
/// Как долго спим, когда следующий пакет ещё не созрел: муксер опрашивает сессию в цикле.
const IDLE_POLL_SLEEP: Duration = Duration::from_millis(2);
/// Поколение входной поверхности кодера (поколения поверхностей экрана — свои, не пересекаются).
const ENCODER_SURFACE_GENERATION: u64 = 1_000;
/// Свободное место, которое сообщает «носитель».
const FREE_SPACE_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Что рекордер видел: файлы, которые он отдал муксеру, и параметры открытий.
#[derive(Default)]
struct RecorderLog {
    files: Vec<PathBuf>,
    opened_audio_specs: Vec<VideoAudioTrackSpec>,
    packets_emitted: u64,
}

/// Рекордер ПК: хранит клип, каталог вывода и журнал того, что произошло.
pub struct PcVideoRecorder {
    clip: Arc<HevcClip>,
    output_directory: PathBuf,
    log: Arc<Mutex<RecorderLog>>,
    /// Часы приложения: ими метятся пакеты, как метит кодер телефона кадры камеры.
    time: SharedTimeSource,
}

impl PcVideoRecorder {
    /// `output_directory` — куда кладутся файлы записей (у каждого приложения теста свой).
    pub fn new(clip: Arc<HevcClip>, output_directory: PathBuf, time: SharedTimeSource) -> Self {
        Self {
            clip,
            output_directory,
            log: Arc::new(Mutex::new(RecorderLog::default())),
            time,
        }
    }

    /// Ручка для теста: читает журнал рекордера после того, как сам рекордер ушёл в приложение.
    pub fn reader(&self) -> RecorderReader {
        RecorderReader {
            log: Arc::clone(&self.log),
        }
    }

    fn lock_log(&self) -> std::sync::MutexGuard<'_, RecorderLog> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Читающая половина журнала рекордера.
#[derive(Clone)]
pub struct RecorderReader {
    log: Arc<Mutex<RecorderLog>>,
}

impl RecorderReader {
    /// Файлы, которые рекордер создал для записей, по порядку.
    pub fn files(&self) -> Vec<PathBuf> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).files.clone()
    }

    /// Сколько пакетов кадров кодер выдал муксеру.
    pub fn packets_emitted(&self) -> u64 {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).packets_emitted
    }

    /// Дорожки звука, с которыми открывали сессии.
    pub fn opened_audio_specs(&self) -> Vec<VideoAudioTrackSpec> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .opened_audio_specs
            .clone()
    }
}

impl VideoRecorderService for PcVideoRecorder {
    fn has_audio_permission(&self) -> bool {
        true
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        Ok(FREE_SPACE_BYTES)
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        // Файл пишет Rust-муксер продукта, а он выбирается звуком `WAV/LPCM` (контейнер `.mov`). Другая дорожка
        // значит, что тест настроен не на тот путь: молча писать «системным муксером» нечем, отказываем громко.
        if !matches!(spec.audio, VideoAudioTrackSpec::ExternalMovLpcm { .. }) {
            return Err(VideoRecorderFailure::EncoderStartFailed {
                reason: format!(
                    "ПК-платформа умеет только путь Rust-муксера `.mov`, получено {:?}",
                    spec.audio
                ),
            });
        }
        let file_name = match &spec.target {
            VideoOutputTarget::MediaStore { display_name, .. } | VideoOutputTarget::SafTree { display_name, .. } => {
                display_name.clone()
            }
            VideoOutputTarget::FilePath { path } => PathBuf::from(path)
                .file_name()
                .map_or_else(|| "clip.mov".to_owned(), |name| name.to_string_lossy().into_owned()),
        };
        let path = self.output_directory.join(file_name);
        let file = File::create(&path).map_err(|error| VideoRecorderFailure::EncoderStartFailed {
            reason: format!("файл записи {} не создан: {error}", path.display()),
        })?;
        {
            let mut log = self.lock_log();
            log.files.push(path.clone());
            log.opened_audio_specs.push(spec.audio);
        }
        Ok(Box::new(ClipSession {
            file: Some(file),
            path,
            surface_taken: false,
            emission: Mutex::new(Emission {
                clip: Arc::clone(&self.clip),
                parameter_sets_sent: false,
                frames_sent: 0,
                next_packet_at: Instant::now(),
                log: Arc::clone(&self.log),
                time: Arc::clone(&self.time),
            }),
            end_of_stream_signaled: AtomicBool::new(false),
        }))
    }

    fn start_foreground_service(&self, _mic_usage: ForegroundMicUsage) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

/// Что меняется при выдаче пакетов. Муксер зовёт `poll_video_packet(&self)`, поэтому состояние под замком.
struct Emission {
    clip: Arc<HevcClip>,
    parameter_sets_sent: bool,
    frames_sent: usize,
    next_packet_at: Instant,
    log: Arc<Mutex<RecorderLog>>,
    time: SharedTimeSource,
}

impl Emission {
    /// Следующий пакет, если он созрел: конфигурация, затем по кадру клипа на каждый период.
    fn next_packet(&mut self) -> Option<VideoEncodedPacket> {
        if !self.parameter_sets_sent {
            self.parameter_sets_sent = true;
            return Some(VideoEncodedPacket {
                is_config: true,
                is_keyframe: false,
                pts_us: 0,
                payload: self.clip.parameter_sets.clone(),
            });
        }
        if Instant::now() < self.next_packet_at {
            return None;
        }
        self.next_packet_at += PACKET_PERIOD;
        let frame = self.clip.frame_for_packet(self.frames_sent);
        self.frames_sent += 1;
        self.log.lock().unwrap_or_else(PoisonError::into_inner).packets_emitted += 1;
        Some(VideoEncodedPacket {
            is_config: false,
            is_keyframe: frame.is_key_frame,
            // Метка пакета — «сейчас» на BOOTTIME в микросекундах, как у кодера телефона.
            pts_us: self.time.boottime().expect("часы читаются").as_nanos() / 1_000,
            payload: frame.annex_b.clone(),
        })
    }
}

/// Открытая сессия: выдаёт пакеты клипа по таймеру.
struct ClipSession {
    file: Option<File>,
    path: PathBuf,
    surface_taken: bool,
    emission: Mutex<Emission>,
    end_of_stream_signaled: AtomicBool,
}

impl VideoRecorderSession for ClipSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            return None;
        }
        self.surface_taken = true;
        Some(headless_surface(ENCODER_SURFACE_GENERATION))
    }

    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        VideoRecorderRuntimeState::Running
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        // Файл завершает Rust-муксер (`publish_mov_draft`); системный путь не используется.
        Err(VideoRecorderFailure::Platform {
            reason: "ПК-платформа не использует системный муксер".to_owned(),
        })
    }

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.file.take()
    }

    fn poll_video_packet(&self, _timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        let packet = self
            .emission
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_packet();
        if let Some(packet) = packet {
            return Ok(VideoPacketPoll::Packet(packet));
        }
        // Конец потока — только после подтверждённой остановки; созревшие до неё пакеты уже выданы выше.
        if self.end_of_stream_signaled.load(Ordering::Acquire) {
            return Ok(VideoPacketPoll::EndOfStream);
        }
        thread::sleep(IDLE_POLL_SLEEP);
        Ok(VideoPacketPoll::Empty)
    }

    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.end_of_stream_signaled.store(true, Ordering::Release);
        Ok(())
    }

    fn publish_mov_draft(&mut self, _final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        Ok(Some(format!("file://{}", self.path.display())))
    }

    fn abort(self: Box<Self>) {}
}
