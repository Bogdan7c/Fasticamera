//! Запись на ПК за настоящим портом записи продукта (`ShellVideoEncoderPort`) и настоящим муксером приложения:
//! кадры с известными картинками скармливаются приёмнику готовых кадров (вместо рендера), а готовый файл читают
//! `ffprobe`/`ffmpeg`. Нужны `ffmpeg` и видеокарта с VAAPI.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod recorder_support;

use std::f64::consts::PI;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use desktop_platform::recorder::{
    DesktopRecorderConfig, DesktopVideoRecorder, MUXER_NOTICE_KEY, RecordingLog, RecordingState, VideoEncoderChoice,
};
use fasticamera::video_recording::ShellVideoEncoderPort;
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream,
    AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};
use shell_contract::ready_frame::ReadyFramePixels;
use shell_contract::video_recorder::VideoRecorderService;
use video_contract::{
    AudioFormat, AudioPipelineMode, AudioRecordingConfig, ContainerFormat, Mp4MuxerBackend, PcmBitDepth,
    StorageDestination, VideoCodec, VideoColorProfile, VideoFps, VideoResolution,
};
use video_output::{ActiveVideoEncoder, EncoderFinishStats, EncoderHealth, VideoEncoderPort, VideoSessionOpenRequest};

use recorder_support::media::{assert_decodes, left_channel, packet_times, probe, worst_psnr};
use recorder_support::{FIRST_PTS_NS, Frames, Stand, shipped_config, stand};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
/// Секунда записи при 30 к/с.
const FRAMES: u32 = 30;
const FINISH_TIMEOUT: Duration = Duration::from_secs(20);
/// Картинка теста гладкая: при заказанном битрейте кодер обязан передавать её заметно точнее этого.
const MIN_PSNR_DB: f64 = 38.0;
/// Щелчок в звуке — через столько после первого кадра видео.
const CLICK_AT_MS: i64 = 500;
/// Микрофон начинает писать раньше первого кадра на столько: это начало обязано быть отрезано.
const MICROPHONE_LEAD_MS: i64 = 200;
/// Допуск положения щелчка в файле, отсчётов (10 мс).
const CLICK_TOLERANCE_SAMPLES: i64 = 480;

/// Микрофон: тишина и щелчок (10 мс тона 1 кГц) в известный момент часов `CLOCK_BOOTTIME`.
#[derive(Default)]
struct ClickMicrophone {
    chunks: Arc<AtomicU64>,
}

struct ClickStream {
    route: AudioRouteInfo,
    cursor: u64,
    chunks: Arc<AtomicU64>,
}

/// Отсчётов в куске (20 мс).
const CHUNK_FRAMES: u64 = 960;

impl AudioCaptureStream for ClickStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }
    fn encoding(&self) -> AudioSampleEncoding {
        AudioSampleEncoding::Pcm16Le
    }
    fn sample_rate_hz(&self) -> u32 {
        48_000
    }
    fn channel_count(&self) -> u8 {
        2
    }
    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        // Быстрее настоящего микрофона, но не вхолостую.
        thread::sleep(Duration::from_millis(3));
        let click_at = (48 * (MICROPHONE_LEAD_MS + CLICK_AT_MS)) as u64;
        out_bytes.clear();
        for index in self.cursor..self.cursor + CHUNK_FRAMES {
            let value = if (click_at..click_at + 480).contains(&index) {
                (16_000.0 * (2.0 * PI * 1_000.0 * (index - click_at) as f64 / 48_000.0).cos()) as i16
            } else {
                0
            };
            out_bytes.extend_from_slice(&value.to_le_bytes());
            out_bytes.extend_from_slice(&value.to_le_bytes());
        }
        let timestamp_boottime_ns =
            FIRST_PTS_NS - MICROPHONE_LEAD_MS * 1_000_000 + (self.cursor as i64) * 1_000_000_000 / 48_000;
        self.cursor += CHUNK_FRAMES;
        self.chunks.fetch_add(1, Ordering::SeqCst);
        Ok(AudioReadStatus {
            frames_read: CHUNK_FRAMES as u32,
            bytes_read: out_bytes.len(),
            timestamp_boottime_ns,
            timestamp_available: true,
        })
    }
    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

impl AudioCaptureService for ClickMicrophone {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        Ok(Box::new(ClickStream {
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source: spec.source,
                actual_backend: AudioActualBackend::AAudioUnprocessed,
                ..AudioRouteInfo::default()
            },
            cursor: 0,
            chunks: Arc::clone(&self.chunks),
        }))
    }
    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Sound {
    Recorded,
    Muted,
}

struct Case {
    container: ContainerFormat,
    color: VideoColorProfile,
    codec: VideoCodec,
    sound: Sound,
}

fn request(case: &Case) -> VideoSessionOpenRequest {
    let mut audio = AudioRecordingConfig::default();
    if case.container == ContainerFormat::Mov {
        audio.format = AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        };
    }
    if case.container == ContainerFormat::Mp4 {
        // Просьба об обработке производителя: микрофон ПК отвечает сырым звуком, и сдвига быть не должно.
        audio.pipeline = AudioPipelineMode::Vendor;
    }
    VideoSessionOpenRequest {
        resolution: VideoResolution::P720,
        output_fps: VideoFps::Fps30,
        codec: case.codec,
        color: case.color,
        bitrate_bps: 12_000_000,
        i_frame_interval_s: 1,
        orientation_hint_degrees: 0,
        records_audio: case.sound == Sound::Recorded,
        audio,
        destination: StorageDestination::DefaultMediaStore,
        container: case.container,
        // Умолчание приложения: системный муксер, которого на ПК нет.
        mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
    }
}

struct Recorded {
    file: PathBuf,
    stats: EncoderFinishStats,
    log: RecordingLog,
    stand_media: recorder_support::Folder,
    notices: Vec<String>,
}

fn record(label: &str, case: Case, pixels: ReadyFramePixels) -> Recorded {
    record_with(shipped_config(), label, case, pixels)
}

fn record_with(config: DesktopRecorderConfig, label: &str, case: Case, pixels: ReadyFramePixels) -> Recorded {
    let Stand {
        journal_folder: _journal_folder,
        private: _private,
        media,
        notices,
        events: _events,
        log,
        recorder,
    } = stand(label, config);
    let recorder: Arc<DesktopVideoRecorder> = Arc::new(recorder);
    let port = ShellVideoEncoderPort::new(Arc::clone(&recorder) as Arc<dyn VideoRecorderService>);
    let microphone = Arc::new(ClickMicrophone::default());
    let chunks = Arc::clone(&microphone.chunks);
    if case.sound == Sound::Recorded {
        // Поправки меток звука — те, с которыми порт создаёт продукт: их не обнуляют, иначе лишний сдвиг не виден.
        port.set_audio_capture(Some(microphone));
    }
    let mut encoder: Box<dyn ActiveVideoEncoder> = port.open(&request(&case)).expect("запись открылась");
    let surface = encoder.take_input_surface().expect("поверхность кодера");
    let receiver = surface.ready_frame_receiver().expect("приёмник готовых кадров");
    let wanted = receiver.request();
    assert_eq!(wanted.pixels, pixels);
    let frames = Frames::default();
    for present_id in 1..=FRAMES {
        receiver.accept(frames.frame(pixels, WIDTH, HEIGHT, present_id));
        assert_eq!(encoder.poll_health(), EncoderHealth::Running);
    }
    if case.sound == Sound::Recorded {
        // Звук должен покрыть всю секунду видео.
        let enough = (MICROPHONE_LEAD_MS as u64 + 1_100) / 20;
        let deadline = Instant::now() + Duration::from_secs(20);
        while chunks.load(Ordering::SeqCst) < enough {
            assert!(Instant::now() < deadline, "звук не читается");
            thread::sleep(Duration::from_millis(5));
        }
    }
    drop((surface, receiver));
    let stats = encoder.finish(FINISH_TIMEOUT).expect("остановка без ошибки");
    assert_eq!(frames.held.load(Ordering::SeqCst), 0, "все кадры отпущены");

    let report = log.reports().remove(0);
    assert_eq!(report.state, RecordingState::Finished);
    let file = report.published_file.expect("файл опубликован");
    Recorded {
        file,
        stats,
        log,
        stand_media: media,
        notices: notices
            .snapshot()
            .iter()
            .map(|notice| notice.key.as_str().to_owned())
            .collect(),
    }
}

/// Общие свойства любого удачного ролика: один файл без черновика, 30 кадров по 30 к/с, декодируется без ошибок,
/// картинки те же.
fn assert_video(recorded: &Recorded, pixels: ReadyFramePixels) -> serde_json::Value {
    let files = recorded.stand_media.files();
    assert_eq!(files.len(), 1, "один файл и никаких черновиков: {files:?}");
    assert!(files[0].starts_with("DCIM/Camera/VID_"), "{files:?}");
    let size = std::fs::metadata(&recorded.file).expect("файл есть").len();
    assert_eq!(recorded.stats.file_size_bytes, size);
    assert!(recorded.stats.container_finalized);
    assert_eq!(recorded.stats.encoded_video_frames, u64::from(FRAMES));
    assert_eq!(
        recorded.stats.media_uri.as_deref(),
        Some(format!("file://{}", recorded.file.display()).as_str())
    );

    assert_decodes(&recorded.file);
    let video = probe(&recorded.file, "v:0");
    let stream = &video["streams"][0];
    assert_eq!(stream["nb_read_frames"], "30");
    assert_eq!(
        (stream["width"].as_u64(), stream["height"].as_u64()),
        (Some(1280), Some(720))
    );
    for (index, time) in packet_times(&video).iter().enumerate() {
        let expected = index as f64 / 30.0;
        assert!(
            (time - expected).abs() < 0.000_2,
            "кадр {index}: {time} вместо {expected}"
        );
    }
    let psnr = worst_psnr(&recorded.file, pixels, WIDTH, HEIGHT, FRAMES);
    println!("{}: худший PSNR {psnr:.1} дБ", recorded.file.display());
    assert!(psnr > MIN_PSNR_DB, "картинка искажена: PSNR {psnr:.1} дБ");
    stream.clone()
}

fn colors(stream: &serde_json::Value) -> [&str; 4] {
    ["color_range", "color_space", "color_transfer", "color_primaries"].map(|key| stream[key].as_str().unwrap_or("нет"))
}

/// Щелчок обязан стоять там же относительно картинки, где он был у микрофона.
fn assert_click(recorded: &Recorded) {
    let samples = left_channel(&recorded.file);
    let first_loud = samples
        .iter()
        .position(|value| value.unsigned_abs() > 4_000)
        .expect("щелчок в файле есть") as i64;
    let expected = CLICK_AT_MS * 48;
    println!("щелчок на отсчёте {first_loud}, ждали {expected}");
    assert!(
        (first_loud - expected).abs() <= CLICK_TOLERANCE_SAMPLES,
        "звук разошёлся с видео: щелчок на {first_loud}, ждали {expected}"
    );
}

#[test]
fn sdr_mp4_with_aac_sound_is_built_by_the_app_muxer_and_stays_in_sync() {
    let case = Case {
        container: ContainerFormat::Mp4,
        color: VideoColorProfile::Sdr8Rec709,
        codec: VideoCodec::Hevc,
        sound: Sound::Recorded,
    };
    let recorded = record("sdr-mp4", case, ReadyFramePixels::Nv12);
    let stream = assert_video(&recorded, ReadyFramePixels::Nv12);
    assert_eq!(stream["codec_name"], "hevc");
    assert_eq!(stream["codec_tag_string"], "hvc1");
    assert_eq!(stream["pix_fmt"], "yuv420p");
    assert_eq!(colors(&stream), ["tv", "bt709", "bt709", "bt709"]);
    let audio = probe(&recorded.file, "a:0");
    assert_eq!(audio["streams"][0]["codec_name"], "aac");
    assert_eq!(audio["streams"][0]["channels"], 2);
    assert_click(&recorded);
    assert!(
        recorded.notices.contains(&MUXER_NOTICE_KEY.to_owned()),
        "{:?}",
        recorded.notices
    );
    let report = recorded.log.reports().remove(0);
    assert!(report.audio_sample_frames >= 48_000, "{}", report.audio_sample_frames);
}

#[test]
fn hlg_mov_with_lpcm_sound_is_ten_bit_with_its_color_tags() {
    let case = Case {
        container: ContainerFormat::Mov,
        color: VideoColorProfile::Hdr10Hlg,
        codec: VideoCodec::Hevc,
        sound: Sound::Recorded,
    };
    let recorded = record("hlg-mov", case, ReadyFramePixels::P010);
    let stream = assert_video(&recorded, ReadyFramePixels::P010);
    assert_eq!(stream["profile"], "Main 10");
    assert_eq!(colors(&stream), ["tv", "bt2020nc", "arib-std-b67", "bt2020"]);
    assert_eq!(probe(&recorded.file, "a:0")["streams"][0]["codec_name"], "pcm_s24le");
    assert_click(&recorded);
    assert!(
        !recorded.notices.contains(&MUXER_NOTICE_KEY.to_owned()),
        ".mov и на телефоне свой муксер"
    );
}

#[test]
fn pq_mp4_without_sound_carries_pq_tags() {
    let case = Case {
        container: ContainerFormat::Mp4,
        color: VideoColorProfile::Hdr10Pq,
        codec: VideoCodec::Hevc,
        sound: Sound::Muted,
    };
    let recorded = record("pq-mp4", case, ReadyFramePixels::P010);
    let stream = assert_video(&recorded, ReadyFramePixels::P010);
    assert_eq!(stream["profile"], "Main 10");
    assert_eq!(colors(&stream), ["tv", "bt2020nc", "smpte2084", "bt2020"]);
}

#[test]
fn log_is_ten_bit_limited_range_without_color_tags_like_on_the_phone() {
    let case = Case {
        container: ContainerFormat::Mov,
        color: VideoColorProfile::LogAcescct,
        codec: VideoCodec::Hevc,
        sound: Sound::Muted,
    };
    let recorded = record("log-mov", case, ReadyFramePixels::P010);
    let stream = assert_video(&recorded, ReadyFramePixels::P010);
    assert_eq!(stream["profile"], "Main 10");
    assert_eq!(colors(&stream), ["tv", "нет", "нет", "нет"]);
}

#[test]
fn h264_mp4_is_a_playable_avc_file() {
    let case = Case {
        container: ContainerFormat::Mp4,
        color: VideoColorProfile::Sdr8Rec709,
        codec: VideoCodec::H264,
        sound: Sound::Muted,
    };
    let recorded = record("h264-mp4", case, ReadyFramePixels::Nv12);
    let stream = assert_video(&recorded, ReadyFramePixels::Nv12);
    assert_eq!(stream["codec_name"], "h264");
    assert_eq!(stream["codec_tag_string"], "avc1");
}

/// Запасной кодер включается только конфигом; ролик от него обязан быть не хуже основного.
#[test]
fn the_vulkan_backup_encoder_chosen_in_the_config_gives_the_same_kind_of_file() {
    let mut config = shipped_config();
    config.video_encoder = VideoEncoderChoice::Vulkan { device: "0".to_owned() };
    let case = Case {
        container: ContainerFormat::Mov,
        color: VideoColorProfile::Hdr10Hlg,
        codec: VideoCodec::Hevc,
        sound: Sound::Muted,
    };
    let recorded = record_with(config, "vulkan", case, ReadyFramePixels::P010);
    let stream = assert_video(&recorded, ReadyFramePixels::P010);
    assert_eq!(stream["profile"], "Main 10");
    assert_eq!(colors(&stream), ["tv", "bt2020nc", "arib-std-b67", "bt2020"]);
}

#[test]
fn an_aborted_recording_leaves_no_file_and_the_next_one_is_complete() {
    let Stand {
        journal_folder: _journal_folder,
        media,
        log,
        recorder,
        ..
    } = stand("abort", shipped_config());
    let port = ShellVideoEncoderPort::new(Arc::new(recorder) as Arc<dyn VideoRecorderService>);
    let case = Case {
        container: ContainerFormat::Mp4,
        color: VideoColorProfile::Sdr8Rec709,
        codec: VideoCodec::Hevc,
        sound: Sound::Muted,
    };
    let frames = Frames::default();
    let mut aborted = port.open(&request(&case)).expect("первая запись");
    let surface = aborted.take_input_surface().expect("поверхность");
    let receiver = surface.ready_frame_receiver().expect("приёмник");
    receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, 1));
    aborted.abort();
    // Рендер ещё держит поверхность: кадр после обрыва отпускается и считается.
    receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, 2));
    drop((surface, receiver));
    assert_eq!(media.files(), Vec::<String>::new(), "от прерванной записи ничего");

    let mut second = port.open(&request(&case)).expect("вторая запись");
    let surface = second.take_input_surface().expect("поверхность");
    let receiver = surface.ready_frame_receiver().expect("приёмник");
    receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, 1));
    drop((surface, receiver));
    second.finish(FINISH_TIMEOUT).expect("остановка");

    let reports = log.reports();
    assert_eq!(reports[0].state, RecordingState::Aborted);
    assert_eq!((reports[0].frames.len(), reports[0].frames_after_close), (1, 1));
    assert_eq!(reports[1].state, RecordingState::Finished);
    assert_eq!(reports[1].frames[0].file_pts_us, 0, "у новой записи своя шкала");
    assert_eq!(media.files().len(), 1);
    assert_eq!(frames.held.load(Ordering::SeqCst), 0);
}
