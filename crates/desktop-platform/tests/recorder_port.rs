//! Приёмник записи без кодека за настоящим портом записи продукта (`ShellVideoEncoderPort`): все три пути файла
//! (системный `.mp4`, Rust `.mov`, Rust `.mp4`), пауза, остановка и учёт кадров. GPU не нужен: кадр «отдаётся
//! кодеру» тем же вызовом поверхности, которым его отдаёт рендер (полный путь с рендером — `recorder_app.rs`).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

#[path = "../../fasticamera-app/tests/video_recording_end_to_end/audio_fakes.rs"]
#[allow(dead_code, reason = "общие подделки звука: тесту нужна часть")]
mod audio_fakes;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use camera_source::{NoticeBoard, NoticeKind};
use desktop_platform::event_link::EventLink;
use desktop_platform::run_journal::{JOURNAL_FILE_NAME, RunJournal};
use desktop_platform::stubs::refusal::{CommandRefusals, PlatformFailureCounter};
use desktop_platform::stubs::video_recorder::{
    DesktopVideoRecorder, FILE_NOT_WRITTEN_NOTICE_KEY, FreeSpace, RecordingLog, RecordingState,
};
use fasticamera::video_recording::ShellVideoEncoderPort;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::{ShellEventReceiver, ShellQueueConfig, shell_event_channel};
use shell_contract::permission::AudioPermission;
use shell_contract::surface::{NativeSurface, PresentedFrame};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::video_recorder::{VideoOutputTarget, VideoRecorderService};
use video_contract::{
    AudioFormat, AudioRecordingConfig, ContainerFormat, Mp4MuxerBackend, PcmBitDepth, StorageDestination, VideoCodec,
    VideoColorProfile, VideoFps, VideoResolution,
};
use video_output::{
    ActiveVideoEncoder, EncoderFinishStats, EncoderHealth, EncoderPauseState, VideoEncoderPort, VideoSessionOpenRequest,
};

/// Период кадра 30 к/с, нс.
const FRAME_PERIOD_NS: i64 = 33_333_333;
/// Метка первого кадра: произвольная точка на часах `CLOCK_BOOTTIME`.
const FIRST_PTS_NS: i64 = 5_000_000_000;
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
/// Сколько ждём первый кусок звука от потока захвата.
const AUDIO_WAIT: Duration = Duration::from_secs(10);

/// Папка теста, удаляется с тестом.
struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fasticamera-recorder-{label}-{}", std::process::id()));
        let _previous_run_leftover = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("папка теста создана");
        Self(path)
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0)
            .expect("папка читается")
            .map(|entry| entry.expect("запись").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _best_effort_cleanup = std::fs::remove_dir_all(&self.0);
    }
}

struct Stand {
    journal_folder: Folder,
    video_folder: Folder,
    notices: NoticeBoard,
    events: ShellEventReceiver,
    log: RecordingLog,
    recorder: Arc<DesktopVideoRecorder>,
}

enum Sound {
    Source,
    Silent,
}

fn stand(label: &str, sound: Sound) -> Stand {
    let journal_folder = Folder::new(&format!("{label}-journal"));
    let video_folder = Folder::new(&format!("{label}-video"));
    let journal = RunJournal::open(
        &journal_folder.0,
        ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1)),
    )
    .expect("журнал");
    let (sender, events) = shell_event_channel(ShellQueueConfig::default()).expect("очередь");
    let refusals = CommandRefusals::new(journal, EventLink::new(sender), PlatformFailureCounter::new());
    let notices = NoticeBoard::default();
    let mut recorder = DesktopVideoRecorder::new(refusals)
        .with_notices(notices.clone())
        .with_storage_directory(video_folder.0.clone());
    if matches!(sound, Sound::Source) {
        recorder = recorder.with_microphone();
    }
    let log = recorder.recording_log();
    Stand {
        journal_folder,
        video_folder,
        notices,
        events,
        log,
        recorder: Arc::new(recorder),
    }
}

impl Stand {
    fn journal_lines(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.journal_folder.0.join(JOURNAL_FILE_NAME))
            .expect("журнал прогона читается")
            .lines()
            .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
            .collect()
    }

    fn calls(&self) -> Vec<String> {
        self.journal_lines()
            .iter()
            .filter(|line| line["service"] == "video_recorder")
            .filter_map(|line| line["call"].as_str().map(str::to_owned))
            .collect()
    }
}

/// Какой из трёх путей записи файла проверяется.
#[derive(Debug, Clone, Copy)]
enum FilePath {
    SystemMp4,
    RustMov,
    RustMp4,
}

fn request(path: FilePath, records_audio: bool) -> VideoSessionOpenRequest {
    let mut audio = AudioRecordingConfig::default();
    let (container, mp4_muxer) = match path {
        FilePath::SystemMp4 => (ContainerFormat::Mp4, Mp4MuxerBackend::SystemMediaMuxer),
        FilePath::RustMov => {
            audio.format = AudioFormat::WavLpcm {
                bits: PcmBitDepth::Bits24,
            };
            (ContainerFormat::Mov, Mp4MuxerBackend::RustIsomMuxer)
        }
        FilePath::RustMp4 => (ContainerFormat::Mp4, Mp4MuxerBackend::RustIsomMuxer),
    };
    VideoSessionOpenRequest {
        resolution: VideoResolution::P720,
        output_fps: VideoFps::Fps30,
        codec: VideoCodec::Hevc,
        color: VideoColorProfile::Sdr8Rec709,
        bitrate_bps: 10_000_000,
        i_frame_interval_s: 1,
        orientation_hint_degrees: 0,
        records_audio,
        audio,
        destination: StorageDestination::DefaultMediaStore,
        container,
        mp4_muxer,
    }
}

struct Recording {
    encoder: Box<dyn ActiveVideoEncoder>,
    surface: NativeSurface,
}

fn start(stand: &Stand, path: FilePath, records_audio: bool) -> Recording {
    let port = ShellVideoEncoderPort::new(Arc::clone(&stand.recorder) as Arc<dyn VideoRecorderService>);
    if records_audio {
        port.set_audio_capture(Some(Arc::new(audio_fakes::FakeAudioCaptureService::live())));
    }
    let file = stand.video_folder.0.join("clip.mov");
    port.set_next_target_override(Some(VideoOutputTarget::FilePath {
        path: file.to_string_lossy().into_owned(),
    }));
    let mut encoder = port.open(&request(path, records_audio)).expect("запись открылась");
    let surface = encoder.take_input_surface().expect("поверхность кодера выдана");
    Recording { encoder, surface }
}

fn present(surface: &NativeSurface, present_id: u32, pts_ns: i64) {
    surface.frame_presented(PresentedFrame { present_id, pts_ns });
}

fn finish(recording: Recording) -> EncoderFinishStats {
    let Recording { encoder, surface } = recording;
    // Рендер отключает кодер и отпускает поверхность ДО остановки записи.
    drop(surface);
    encoder.finish(FINISH_TIMEOUT).expect("остановка без ошибки")
}

fn wait_for_audio(log: &RecordingLog) {
    let deadline = Instant::now() + AUDIO_WAIT;
    while log
        .reports()
        .last()
        .is_none_or(|report| report.audio_sample_frames == 0)
    {
        assert!(Instant::now() < deadline, "звук до приёмника не дошёл");
        thread::sleep(Duration::from_millis(20));
    }
}

fn assert_no_files(folder: &Path, entries: &[String]) {
    assert!(entries.is_empty(), "в {folder:?} появились файлы: {entries:?}");
}

/// Запись с паузой: кадры приняты по одному разу, шкала файла непрерывна, остановка успешна, файла нет.
fn record_with_pause(label: &str, path: FilePath, sound: Sound) {
    let records_audio = matches!(sound, Sound::Source);
    let stand = stand(label, sound);
    let mut recording = start(&stand, path, records_audio);
    assert_eq!(
        stand.log.reports().len(),
        1,
        "открытая запись видна приёмнику до первого кадра"
    );

    // Рендер отдаёт метки уже за вычетом паузы: после паузы шкала продолжается следующим периодом.
    let pts: Vec<i64> = (0..6).map(|index| FIRST_PTS_NS + index * FRAME_PERIOD_NS).collect();
    for (present_id, pts_ns) in (1..).zip(&pts[..3]) {
        present(&recording.surface, present_id, *pts_ns);
    }
    recording.encoder.set_paused(EncoderPauseState::Paused);
    recording.encoder.set_paused(EncoderPauseState::Recording {
        total_paused_offset_ns: 2_000_000_000,
    });
    for (present_id, pts_ns) in (4..).zip(&pts[3..]) {
        present(&recording.surface, present_id, *pts_ns);
    }
    assert_eq!(recording.encoder.poll_health(), EncoderHealth::Running);
    if records_audio && !matches!(path, FilePath::RustMov) {
        wait_for_audio(&stand.log);
    }
    let stats = finish(recording);

    let report = stand.log.reports().remove(0);
    assert_eq!(report.state, RecordingState::Finished);
    assert_eq!((report.width, report.height, report.fps), (1280, 720, 30));
    let received: Vec<(u32, i64)> = report.frames.iter().map(|f| (f.present_id, f.pts_ns)).collect();
    let presented: Vec<(u32, i64)> = (1..).zip(pts.iter().copied()).collect();
    assert_eq!(received, presented, "каждый отданный кадр принят ровно один раз");
    let file_times: Vec<i64> = report.frames.iter().map(|f| f.file_pts_us).collect();
    let expected: Vec<i64> = pts.iter().map(|ns| ns / 1_000 - FIRST_PTS_NS / 1_000).collect();
    assert_eq!(
        file_times, expected,
        "шкала файла: от нуля, без дыры на паузе ({path:?})"
    );
    assert_eq!(
        (report.repeated_frames, report.missing_frames, report.forced_pts_steps),
        (0, 0, 0)
    );

    assert!(stats.container_finalized, "пустота файла не выдана за обрыв ({path:?})");
    assert_eq!(
        (stats.media_uri, stats.file_path, stats.file_size_bytes),
        (None, None, 0),
        "«сохранённого» файла нет ({path:?})"
    );
    match path {
        FilePath::SystemMp4 => assert_eq!(stats.encoded_video_frames, 6),
        // Rust-муксер считает только записанные в контейнер пакеты, а пакетов без кодера нет.
        FilePath::RustMov | FilePath::RustMp4 => assert_eq!(stats.encoded_video_frames, 0),
    }
    assert_no_files(&stand.video_folder.0, &stand.video_folder.entries());

    // Rust-муксер паузу сессии не передаёт (метки уже без паузы), системный путь передаёт.
    let calls: &[&str] = match path {
        FilePath::SystemMp4 => &["open", "pause", "resume", "finish"],
        FilePath::RustMov | FilePath::RustMp4 => &["open", "finish"],
    };
    assert_eq!(stand.calls(), calls);
    let finish_line = stand.journal_lines().pop().expect("строка остановки");
    assert_eq!(finish_line["outcome"], "done");
    assert!(
        finish_line["detail"]
            .as_str()
            .is_some_and(|text| text.contains("принято кадров 6")),
        "{finish_line}"
    );
    let notices = stand.notices.snapshot();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].key.as_str(), FILE_NOT_WRITTEN_NOTICE_KEY);
    assert_eq!(notices[0].kind, NoticeKind::Unavailable);
    assert!(notices[0].text.starts_with("файл не пишется"), "{notices:?}");
}

#[test]
fn system_mp4_path_with_aac_sound_stops_cleanly_without_a_file() {
    record_with_pause("system-mp4", FilePath::SystemMp4, Sound::Source);
}

#[test]
fn rust_mov_path_stops_cleanly_without_a_file() {
    record_with_pause("rust-mov", FilePath::RustMov, Sound::Silent);
}

#[test]
fn rust_mov_path_with_lpcm_sound_stops_cleanly_without_a_file() {
    record_with_pause("rust-mov-sound", FilePath::RustMov, Sound::Source);
}

#[test]
fn rust_mp4_path_with_aac_sound_stops_cleanly_without_a_file() {
    record_with_pause("rust-mp4", FilePath::RustMp4, Sound::Source);
}

#[test]
fn repeated_lost_and_late_frames_are_counted_and_not_put_on_the_file_timeline_twice() {
    let stand = stand("accounting", Sound::Silent);
    let recording = start(&stand, FilePath::SystemMp4, false);
    let surface = &recording.surface;
    present(surface, 1, FIRST_PTS_NS);
    present(surface, 1, FIRST_PTS_NS);
    // Номера 2 и 3 не пришли; метка кадра 4 не выросла — сдвигается на микросекунду и считается.
    present(surface, 4, FIRST_PTS_NS);
    present(surface, 3, FIRST_PTS_NS + FRAME_PERIOD_NS);
    let Recording { mut encoder, surface } = recording;
    let _still_held_by_a_broken_renderer = encoder.take_input_surface();
    encoder.finish(FINISH_TIMEOUT).expect("остановка без ошибки");
    present(&surface, 5, FIRST_PTS_NS + 2 * FRAME_PERIOD_NS);

    let report = stand.log.reports().remove(0);
    let accepted: Vec<(u32, i64)> = report.frames.iter().map(|f| (f.present_id, f.file_pts_us)).collect();
    assert_eq!(accepted, [(1, 0), (4, 1)]);
    assert_eq!(report.repeated_frames, 2, "повтор номера 1 и отставший номер 3");
    assert_eq!(report.missing_frames, 2);
    assert_eq!(report.forced_pts_steps, 1);
    assert_eq!(report.frames_after_close, 1);
}

#[test]
fn aborted_recording_is_reported_as_aborted_and_the_next_one_starts_from_zero() {
    let stand = stand("abort", Sound::Silent);
    let recording = start(&stand, FilePath::RustMov, false);
    present(&recording.surface, 1, FIRST_PTS_NS);
    recording.encoder.abort();
    let second = start(&stand, FilePath::SystemMp4, false);
    present(&second.surface, 1, FIRST_PTS_NS + FRAME_PERIOD_NS);
    finish(second);

    let reports = stand.log.reports();
    assert_eq!(reports[0].state, RecordingState::Aborted);
    assert_eq!(reports[0].frames.len(), 1);
    assert_eq!(reports[1].state, RecordingState::Finished);
    assert_eq!(reports[1].frames[0].file_pts_us, 0, "у новой записи своя шкала");
    assert_eq!(stand.calls(), ["open", "abort", "open", "finish"]);
    assert_no_files(&stand.video_folder.0, &stand.video_folder.entries());
}

#[test]
fn sound_permission_follows_the_source_and_free_space_is_the_real_disk_value() {
    let silent = stand("silent", Sound::Silent);
    assert!(!silent.recorder.has_audio_permission());
    silent.recorder.request_audio_permission();
    assert!(matches!(
        silent.events.try_recv(),
        Ok(ShellEvent::AudioPermission(AudioPermission::Denied))
    ));

    let sounding = stand("sounding", Sound::Source);
    assert!(sounding.recorder.has_audio_permission());
    sounding.recorder.request_audio_permission();
    assert!(matches!(
        sounding.events.try_recv(),
        Ok(ShellEvent::AudioPermission(AudioPermission::Granted))
    ));

    // Папки записи ещё нет: место берётся с диска ближайшей существующей папки, а не отвечается отказом.
    let missing = sounding.video_folder.0.join("not-yet").join("clip.mp4");
    let free = sounding
        .recorder
        .available_space_bytes(&VideoOutputTarget::FilePath {
            path: missing.to_string_lossy().into_owned(),
        })
        .expect("диск измерен");
    let measured = free_bytes_by_df(&sounding.video_folder.0);
    let tolerance = measured / 10;
    assert!(
        free.abs_diff(measured) <= tolerance,
        "свободное место {free} расходится с диском {measured}"
    );

    // Прогон, который сравнивают, объявляет место сам: диск ПК ни при чём.
    let declared = Arc::into_inner(sounding.recorder)
        .expect("приёмник больше никому не нужен")
        .with_free_space(FreeSpace::Declared(7));
    let target = VideoOutputTarget::FilePath {
        path: missing.to_string_lossy().into_owned(),
    };
    assert_eq!(declared.available_space_bytes(&target).expect("объявлено"), 7);
}

/// Независимое измерение свободного места тестом: `df` той же папки.
fn free_bytes_by_df(folder: &Path) -> u64 {
    let output = std::process::Command::new("df")
        .args(["--output=avail", "--block-size=1"])
        .arg(folder)
        .output()
        .expect("df запускается");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .nth(1)
        .and_then(|line| line.trim().parse().ok())
        .expect("df ответил числом байт")
}
