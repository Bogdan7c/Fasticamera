//! Общее для тестов записи без рендера: служба записи в своей папке, кадры с известными картинками (своя
//! [`ReadyFrameMemory`]) и чтение готового файла чужой реализацией (`ffprobe`/`ffmpeg`).

#![allow(dead_code, reason = "каждый тестовый файл берёт свою часть помощников")]

pub mod media;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use camera_source::NoticeBoard;
use desktop_platform::event_link::EventLink;
use desktop_platform::recorder::{DesktopRecorderConfig, DesktopVideoRecorder, RecorderDirectories, RecordingLog};
use desktop_platform::run_journal::{JOURNAL_FILE_NAME, RunJournal};
use desktop_platform::stubs::refusal::{CommandRefusals, PlatformFailureCounter};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::event_queue::{ShellEventReceiver, ShellQueueConfig, shell_event_channel};
use shell_contract::ready_frame::{ReadyFrame, ReadyFramePixels};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::video_recorder::{
    PacketJournalBackend, PacketJournaling, VideoAudioTrackSpec, VideoCodecKind, VideoOutputTarget, VideoRecorderColor,
    VideoRecorderSpec,
};

/// Период кадра 30 к/с, нс.
pub const FRAME_PERIOD_NS: i64 = 33_333_333;
/// Метка первого кадра: произвольная точка на часах `CLOCK_BOOTTIME`.
pub const FIRST_PTS_NS: i64 = 5_000_000_000;

/// Настройки кодера из репозитория.
pub fn shipped_config() -> DesktopRecorderConfig {
    DesktopRecorderConfig::from_json(include_str!("../../config/recorder.json")).expect("настройки из репозитория")
}

/// Папка теста, удаляется с тестом.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-recorder-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _previous_run_leftover = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("папка теста создана");
        Self(path)
    }

    /// Все файлы папки со всеми подпапками, путями от неё.
    pub fn files(&self) -> Vec<String> {
        fn walk(root: &Path, directory: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(directory).expect("папка читается") {
                let path = entry.expect("запись").path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(path.strip_prefix(root).expect("внутри").display().to_string());
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.0, &self.0, &mut files);
        files.sort();
        files
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _best_effort_cleanup = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Stand {
    pub journal_folder: Folder,
    pub media: Folder,
    pub private: Folder,
    pub notices: NoticeBoard,
    pub events: ShellEventReceiver,
    pub log: RecordingLog,
    pub recorder: DesktopVideoRecorder,
}

/// Служба записи с микрофоном, доской пометок и своими папками.
pub fn stand(label: &str, config: DesktopRecorderConfig) -> Stand {
    let journal_folder = Folder::new(&format!("{label}-journal"));
    let media = Folder::new(&format!("{label}-media"));
    let private = Folder::new(&format!("{label}-private"));
    let journal = RunJournal::open(
        &journal_folder.0,
        ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1)),
    )
    .expect("журнал");
    let (sender, events) = shell_event_channel(ShellQueueConfig::default()).expect("очередь");
    let refusals = CommandRefusals::new(journal, EventLink::new(sender), PlatformFailureCounter::new());
    let notices = NoticeBoard::default();
    let recorder = DesktopVideoRecorder::new(
        refusals,
        config,
        RecorderDirectories {
            media: media.0.clone(),
            private: private.0.clone(),
        },
    )
    .with_notices(notices.clone())
    .with_microphone();
    let log = recorder.recording_log();
    Stand {
        journal_folder,
        media,
        private,
        notices,
        events,
        log,
        recorder,
    }
}

impl Stand {
    pub fn journal_lines(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.journal_folder.0.join(JOURNAL_FILE_NAME))
            .expect("журнал прогона читается")
            .lines()
            .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
            .collect()
    }

    /// Обращения к службе записи: вызов и исход.
    pub fn calls(&self) -> Vec<(String, String)> {
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        self.journal_lines()
            .iter()
            .filter(|line| line["service"] == "video_recorder")
            .map(|line| (text(&line["call"]), text(&line["outcome"])))
            .collect()
    }
}

/// Заказ записи, каким его делает приложение: HEVC 640x360, 30 к/с, дорожка `.mov`.
pub fn spec(name: &str) -> VideoRecorderSpec {
    VideoRecorderSpec {
        target: VideoOutputTarget::MediaStore {
            display_name: name.to_owned(),
            relative_path: "DCIM/Camera".to_owned(),
            mime_type: "video/mp4".to_owned(),
        },
        width: 640,
        height: 360,
        fps: 30,
        bitrate_bps: 4_000_000,
        i_frame_interval_s: 1,
        orientation_hint_degrees: 0,
        codec: VideoCodecKind::Hevc,
        color: VideoRecorderColor::Sdr8Bt709,
        audio: VideoAudioTrackSpec::ExternalMovLpcm {
            sample_rate_hz: 48_000,
            channel_count: 2,
            bits_per_sample: 16,
        },
        packet_journal: PacketJournaling::Off,
        packet_journal_backend: PacketJournalBackend::RustMov,
    }
}

/// Картинка номер `index`: плавный градиент и светлый квадрат, который переезжает каждый кадр.
pub fn picture(pixels: ReadyFramePixels, width: u32, height: u32, index: u32) -> Vec<u8> {
    let (width, height) = (width as usize, height as usize);
    let square_left = (index as usize * 24) % (width - 64);
    let luma = |x: usize, y: usize| -> u16 {
        if (square_left..square_left + 64).contains(&x) && (64..128).contains(&y) {
            200
        } else {
            (40 + (x * 100 / width) + (y * 60 / height)) as u16
        }
    };
    let mut samples = Vec::with_capacity(width * height * 3 / 2);
    for y in 0..height {
        samples.extend((0..width).map(|x| luma(x, y)));
    }
    for y in 0..height / 2 {
        for x in 0..width / 2 {
            samples.push((100 + x * 100 / width) as u16);
            samples.push((150 - y * 60 / height) as u16);
        }
    }
    match pixels {
        ReadyFramePixels::Nv12 => samples.into_iter().map(|value| value as u8).collect(),
        // 10 бит в старших разрядах 16-битного слова: значения 8 бит, растянутые вчетверо.
        ReadyFramePixels::P010 => samples
            .into_iter()
            .flat_map(|value| (value << 8).to_le_bytes())
            .collect(),
    }
}

/// Память кадра, считающая, сколько кадров ещё не отпущено.
struct Memory {
    bytes: Vec<u8>,
    held: Arc<AtomicUsize>,
}

impl shell_contract::ready_frame::ReadyFrameMemory for Memory {
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.held.fetch_sub(1, Ordering::SeqCst);
    }
}

/// «Рендер» теста: отдаёт приёмнику готовые кадры.
#[derive(Default)]
pub struct Frames {
    /// Сколько отданных кадров приёмник ещё держит.
    pub held: Arc<AtomicUsize>,
}

impl Frames {
    /// Кадр с номером показа `present_id` и картинкой того же номера, метка — по 30 к/с.
    pub fn frame(&self, pixels: ReadyFramePixels, width: u32, height: u32, present_id: u32) -> ReadyFrame {
        self.held.fetch_add(1, Ordering::SeqCst);
        ReadyFrame {
            present_id,
            pts_ns: FIRST_PTS_NS + i64::from(present_id - 1) * FRAME_PERIOD_NS,
            width,
            height,
            pixels,
            memory: Box::new(Memory {
                bytes: picture(pixels, width, height, present_id - 1),
                held: Arc::clone(&self.held),
            }),
        }
    }
}
