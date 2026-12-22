//! Журнал «чёрный ящик» на сквозном стенде записи: настоящий `ProductVideoRecorder`, Rust-муксер `.mov` с поддельной
//! сессией платформы и `ffprobe` по готовому файлу. Журнал сверяется с файлом пакет за пакетом: время файла в журнале
//! — это ровно то, что видит `ffprobe` в контейнере.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use fasticamera::flight_recorder::{FlightRecorder, FlightRecorderLink, FlightRecorderSection, RecorderIdentity};
use fasticamera::video_recording::{ProductVideoRecorder, VideoStartFailure, VideoStopOutcome};
use fasticamera::viewfinder_control::RenderControl;
use frame_journal::{AppInfo, DeviceInfo};
use render_loop::viewfinder::VideoProbeChainMode;
use serde_json::Value;
use settings_contract::FlightRecorderSwitch;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AudioDspSettings, AudioFormat, AudioPipelineMode, AudioRecordingConfig, AudioSourceKind, BitratePreset,
    LowSpaceWarningThreshold, Mp4MuxerBackend, PcmBitDepth, StorageDestination, VideoCodec, VideoColorProfile,
    VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason, resolve_video_profile,
};

use super::audio_fakes::FakeAudioCaptureService;
use super::audio_mov::{FakeMovVideoRecorder, generate_test_hevc};
use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, RecordingPlatformBridge};

const START_NS: i64 = 1_000_000_000;
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Каталог теста, который чистится в конце.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "fasticamera-journal-e2e-{label}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("каталог теста");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("каталог теста не удалён: {error}");
        }
    }
}

/// Журнал над каталогом `directory`; `switch` — тумблер настроек, `launch_override` — параметр запуска.
fn journal_link(
    directory: &Path,
    switch: FlightRecorderSwitch,
    launch_override: Option<&str>,
) -> (FlightRecorder, FlightRecorderLink) {
    let launch = FlightRecorderSection {
        directory: Some(directory.to_string_lossy().into_owned()),
        launch_override: launch_override.map(str::to_owned),
        ..FlightRecorderSection::default()
    }
    .validate()
    .expect("секция верна");
    let recorder = FlightRecorder::start(
        &launch,
        RecorderIdentity {
            app: AppInfo {
                version: "e2e".to_owned(),
                build_type: "debug".to_owned(),
            },
            device: DeviceInfo {
                model: "e2e-phone".to_owned(),
            },
            build_revision: None,
            simulator: None,
        },
    );
    let link = recorder.link().clone();
    link.post_debug_settings(settings_contract::DebugSettings::default().with_recorder(switch));
    assert!(link.wait_until_idle(IDLE_TIMEOUT), "управляющий поток применил тумблер");
    (recorder, link)
}

/// Файлы журналов в каталоге.
pub(super) fn journal_paths(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.to_string_lossy().ends_with(".journal.jsonl"))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
}

pub(super) fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
        .collect()
}

/// Пакет видеодорожки по `ffprobe`: метка файла в мкс и признак ключевого кадра.
#[derive(Debug, PartialEq)]
struct ProbedVideoPacket {
    pts_us: i64,
    key_frame: bool,
}

fn probe_video_packets(file: &Path) -> Vec<ProbedVideoPacket> {
    let output = Command::new("/usr/bin/ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_packets", "-of", "json"])
        .arg(file)
        .output()
        .expect("ffprobe запускается");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let json: Value = serde_json::from_slice(&output.stdout).expect("ffprobe отдал JSON");
    json["packets"]
        .as_array()
        .expect("список пакетов")
        .iter()
        .map(|packet| {
            // `pts_time` — секунды с шестью знаками, то есть ровно мкс.
            let seconds: f64 = packet["pts_time"].as_str().expect("pts_time").parse().expect("число");
            ProbedVideoPacket {
                pts_us: (seconds * 1_000_000.0).round() as i64,
                key_frame: packet["flags"].as_str().expect("flags").contains('K'),
            }
        })
        .collect()
}

/// Итог одной записи `.mov` с паузой.
pub(super) struct MovRun {
    pub(super) file: PathBuf,
    /// Каталог журналов этого прогона.
    pub(super) journals: PathBuf,
    _scratch: Scratch,
}

/// Запись `.mov` (WAV/LPCM, Rust-муксер) с паузой: старт → пауза → возобновление → стоп. Часы стенда двигаются
/// вручную, поэтому границы действий в журнале известны точно: старт `START_NS`, пауза `+100 мс`, возобновление
/// `+300 мс`, стоп `+400 мс`.
fn record_mov_with_pause(switch: FlightRecorderSwitch, launch_override: Option<&str>) -> MovRun {
    record_mov_with_pause_and_inputs(switch, launch_override, |_, _| {})
}

/// Этап записи, на котором тест может сыграть вход человека.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunStage {
    /// Запись ещё не стартовала (файл журнала не открыт).
    BeforeStart,
    /// Запись идёт (файл журнала открыт, часы стоят на старте).
    Recording,
}

/// То же, что [`record_mov_with_pause`], но тест получает связь с журналом на двух этапах и играет входы человека (sim-05).
pub(super) fn record_mov_with_pause_and_inputs(
    switch: FlightRecorderSwitch,
    launch_override: Option<&str>,
    mut play_inputs: impl FnMut(&FlightRecorderLink, RunStage),
) -> MovRun {
    let scratch = Scratch::new("mov");
    let journals = scratch.0.join("flight-recorder");
    let file = scratch.0.join("clip.mov");
    let (_recorder, link) = journal_link(&journals, switch, launch_override);

    let (csd, frames) = generate_test_hevc();
    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(START_NS));
    let mut recorder = ProductVideoRecorder::new(
        Arc::new(FakeMovVideoRecorder {
            csd,
            frames,
            last_aac_queue: Mutex::new(None),
        }),
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as shell_contract::time_source::SharedTimeSource,
    )
    .with_audio_capture(Arc::new(FakeAudioCaptureService::new(START_NS)))
    .with_recording_journal(link.recording_journal());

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
    let audio = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
        format: AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        },
        source: AudioSourceKind::BuiltIn,
        dsp: AudioDspSettings::default(),
    };
    play_inputs(&link, RunStage::BeforeStart);
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            audio,
            VideoProbeChainMode::UnifiedVideoIsp,
            Some(VideoOutputTarget::FilePath {
                path: file.to_string_lossy().into_owned(),
            }),
        )
        .expect("запись стартовала");
    play_inputs(&link, RunStage::Recording);
    // Поддельная сессия сразу отдаёт шесть кадров; ждём, пока поток муксера положит их и чанки звука в файл.
    thread::sleep(Duration::from_millis(400));
    clock.advance_ms(100);
    recorder.pause().expect("пауза");
    clock.advance_ms(200);
    recorder.resume().expect("возобновление");
    thread::sleep(Duration::from_millis(100));
    clock.advance_ms(100);
    let outcome = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, &*render, Duration::from_secs(5))
        .expect("стоп");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)), "{outcome:?}");
    MovRun {
        file,
        journals,
        _scratch: scratch,
    }
}

#[test]
fn the_journal_of_a_paused_recording_matches_the_container_packet_by_packet() {
    let run = record_mov_with_pause(FlightRecorderSwitch::On, None);

    let paths = journal_paths(&run.journals);
    assert_eq!(paths.len(), 1, "один журнал на запись: {paths:?}");
    assert_eq!(
        paths[0].file_name().and_then(|n| n.to_str()),
        Some("clip.journal.jsonl"),
        "имя файла журнала — по видеофайлу"
    );
    let lines = read_lines(&paths[0]);

    // Заголовок: что за файл и каким муксером он пишется.
    let header = &lines[0];
    assert_eq!(header["k"], "header");
    // Схема журнала 3 с sim-05: у каждой строки тела есть порядковый номер `n`; строки видео остались прежними.
    assert_eq!(header["schema"], frame_journal::JOURNAL_SCHEMA_VERSION);
    assert_eq!(header["schema"], 3);
    assert_eq!(
        header["video"]["file_name"], "clip.mov",
        "полное имя файла с расширением"
    );
    assert_eq!(header["video"]["container"], "mov");
    assert_eq!(header["video"]["muxer_backend"], "rust_mov");
    assert_eq!(header["video"]["codec"], "hevc");
    let (width, height) = VideoResolution::P1080.dimensions();
    assert_eq!(
        (header["video"]["width"].as_u64(), header["video"]["height"].as_u64()),
        (Some(width.into()), Some(height.into()))
    );
    assert_eq!(header["device"]["model"], "e2e-phone");

    // Действия: по порядку и ровно на границах часов стенда.
    let actions: Vec<(String, Option<i64>)> = lines
        .iter()
        .filter(|line| line["k"] == "action")
        .map(|line| {
            (
                line["action"].as_str().expect("имя").to_owned(),
                line["boundary_ns"].as_i64(),
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            ("record_start", START_NS),
            ("record_pause", START_NS + 100_000_000),
            ("record_resume", START_NS + 300_000_000),
            ("record_stop", START_NS + 400_000_000),
        ]
        .map(|(name, boundary)| (name.to_owned(), Some(boundary)))
    );

    // Пакеты: по записи на КАЖДЫЙ видеопакет файла, метка файла — та, что у ffprobe.
    let video: Vec<&Value> = lines
        .iter()
        .filter(|line| line["k"] == "muxer_packet" && line["track"] == "video")
        .collect();
    let probed = probe_video_packets(&run.file);
    assert_eq!(
        video.len(),
        probed.len(),
        "журнал и контейнер называют одно и то же число видеопакетов"
    );
    assert_eq!(probed.len(), 6);
    for (index, (record, packet)) in video.iter().zip(&probed).enumerate() {
        assert_eq!(record["backend"], "rust_mov");
        assert_eq!(record["outcome"], "written");
        assert_eq!(
            record["file_pts_us"].as_i64(),
            Some(packet.pts_us),
            "метка файла пакета {index}"
        );
        assert_eq!(
            record["key_frame"].as_bool(),
            Some(packet.key_frame),
            "ключевой кадр {index}"
        );
        // Метка кодера — как её отдала поддельная сессия: `1_000_000 + index * 33_333` мкс.
        assert_eq!(
            record["raw_pts_us"].as_i64(),
            Some(1_000_000 + index as i64 * 33_333),
            "метка кодера {index}"
        );
        assert!(
            record.get("forced_step_us").is_none(),
            "метки кодера росли сами: сдвига нет"
        );
    }
    // Звук тоже в журнале, дорожка и метки файла строго растут.
    let audio_stamps: Vec<i64> = lines
        .iter()
        .filter(|line| line["k"] == "muxer_packet" && line["track"] == "audio")
        .map(|line| {
            line["file_pts_us"]
                .as_i64()
                .expect("метка файла у записанного пакета звука")
        })
        .collect();
    assert!(!audio_stamps.is_empty(), "пакеты звука попали в журнал");
    assert!(
        audio_stamps.windows(2).all(|pair| pair[0] < pair[1]),
        "метки звука растут: {audio_stamps:?}"
    );

    // Итог: журнал закрыт штатно, счёт пакетов сходится со строками, потерь нет.
    let footer = lines.last().expect("итог");
    assert_eq!(footer["k"], "footer");
    assert_eq!(footer["records_lost"], 0);
    let packets_in_file = lines.iter().filter(|line| line["k"] == "muxer_packet").count();
    assert_eq!(footer["counts"]["muxer_packet"].as_u64(), Some(packets_in_file as u64));
    assert_eq!(footer["counts"]["action"], 4);
}

#[test]
fn a_switched_off_journal_writes_no_file_and_the_video_file_is_the_same() {
    let with_journal = record_mov_with_pause(FlightRecorderSwitch::On, None);
    let by_setting = record_mov_with_pause(FlightRecorderSwitch::Off, None);
    let by_launch = record_mov_with_pause(FlightRecorderSwitch::On, Some("off"));

    assert_eq!(journal_paths(&with_journal.journals).len(), 1);
    for run in [&by_setting, &by_launch] {
        assert!(
            journal_paths(&run.journals).is_empty(),
            "выключенный журнал файла не создаёт"
        );
    }
    // Видеодорожка файла не зависит от журнала: те же метки и ключевые кадры (звук считает живой поток — не сравниваем).
    let expected = probe_video_packets(&with_journal.file);
    assert_eq!(expected.len(), 6);
    assert_eq!(probe_video_packets(&by_setting.file), expected);
    assert_eq!(probe_video_packets(&by_launch.file), expected);
}

/// Рекордер системного MP4 с журналом: `try_start` падает по подстроенной причине, журнал обязан закрыться.
pub(super) struct FailingStart {
    pub(super) platform: Arc<FakeShellPlatform>,
    pub(super) clock: Arc<FakeClock>,
    pub(super) render: Arc<FakeRender>,
    pub(super) recorder: ProductVideoRecorder,
    pub(super) link: FlightRecorderLink,
    pub(super) journals: PathBuf,
    _scratch: Scratch,
    _recorder_owner: FlightRecorder,
}

pub(super) fn failing_start_rig(label: &str) -> FailingStart {
    let scratch = Scratch::new(label);
    let journals = scratch.0.join("flight-recorder");
    let (owner, link) = journal_link(&journals, FlightRecorderSwitch::On, None);
    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(START_NS));
    let recorder = ProductVideoRecorder::new(
        Arc::new(RecordingPlatformBridge(Arc::clone(&platform))),
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as shell_contract::time_source::SharedTimeSource,
    )
    .with_render_status(Arc::clone(&render) as Arc<dyn fasticamera::gpu_services::RenderStatusSource>)
    .with_recording_journal(link.recording_journal());
    FailingStart {
        platform,
        clock,
        render,
        recorder,
        link,
        journals,
        _scratch: scratch,
        _recorder_owner: owner,
    }
}

pub(super) fn try_start_system_mp4(rig: &mut FailingStart) -> Result<(), VideoStartFailure> {
    let profile = resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447());
    rig.recorder.try_start_with_mp4_muxer(
        &profile,
        StorageDestination::DefaultMediaStore,
        LowSpaceWarningThreshold::Gb5,
        90,
        AudioRecordingConfig::default(),
        VideoProbeChainMode::UnifiedVideoIsp,
        Mp4MuxerBackend::SystemMediaMuxer,
        None,
    )
}

/// Журнал закрыт (итог есть), в нём заголовок системного MP4 и нет `record_start`; возвращает события журнала.
pub(super) fn closed_journal_of_a_failed_start(rig: &FailingStart) -> Vec<Value> {
    assert!(rig.link.wait_until_idle(IDLE_TIMEOUT));
    let paths = journal_paths(&rig.journals);
    assert_eq!(paths.len(), 1, "журнал неудавшегося старта сохранён: {paths:?}");
    let lines = read_lines(&paths[0]);
    assert_eq!(lines[0]["k"], "header");
    assert_eq!(lines[0]["video"]["muxer_backend"], "system_mp4");
    let file_name = lines[0]["video"]["file_name"].as_str().expect("имя файла");
    assert!(
        file_name.starts_with("VID_") && file_name.ends_with(".mp4"),
        "{file_name}"
    );
    assert_eq!(
        lines.last().expect("итог")["k"],
        "footer",
        "журнал закрыт, а не оборван"
    );
    assert!(
        lines.iter().all(|line| line["action"] != "record_start"),
        "запись не началась: действия старта нет"
    );
    lines
}

#[test]
fn a_refused_arm_leaves_a_closed_journal_with_the_arm_failure_event() {
    let mut rig = failing_start_rig("arm-failed");
    rig.render.reject_arm_outcome.store(true, Ordering::SeqCst);

    let failure = try_start_system_mp4(&mut rig).expect_err("рендер отказал во взводе");

    assert!(
        matches!(failure, VideoStartFailure::PreviewArmFailed { .. }),
        "{failure:?}"
    );
    let lines = closed_journal_of_a_failed_start(&rig);
    let event = lines
        .iter()
        .find(|line| line["event"] == "arm_failed")
        .expect("отказ взвода записан событием");
    assert_eq!(event["reason"], "render_rejected");
    assert_eq!(lines.last().expect("итог")["events"]["arm_failed"], 1);
}

#[test]
fn an_attach_the_render_never_confirms_leaves_a_closed_journal_with_the_attach_timeout_event() {
    let mut rig = failing_start_rig("attach-timeout");
    rig.render.unanswered_attach.store(true, Ordering::SeqCst);

    let failure = try_start_system_mp4(&mut rig).expect_err("рендер не подтвердил подключение");

    assert!(
        matches!(failure, VideoStartFailure::PreviewChainRejected { .. }),
        "{failure:?}"
    );
    let lines = closed_journal_of_a_failed_start(&rig);
    assert!(
        lines.iter().any(|line| line["event"] == "attach_timeout"),
        "ожидание подключения кодера записано событием"
    );
}

#[test]
fn a_still_taken_during_the_recording_is_an_action_between_resume_and_stop() {
    let scratch = Scratch::new("still");
    let journals = scratch.0.join("flight-recorder");
    let (_owner, link) = journal_link(&journals, FlightRecorderSwitch::On, None);
    let mut rig = super::still_during_recording::recording_rig_journaled(0, link.recording_journal());
    super::still_during_recording::pause_and_resume(&mut rig);

    rig.recorder
        .trigger_video_still(fasticamera::video_recording::VideoStillFormatChoice::Heif)
        .expect("фото принято в работу")
        .recv_timeout(Duration::from_secs(2))
        .expect("рабочий поток ответил")
        .expect("фото сохранено");
    let outcome = rig
        .recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            rig.fake_render.as_ref(),
            Duration::from_secs(5),
        )
        .expect("стоп");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)), "{outcome:?}");

    let paths = journal_paths(&journals);
    assert_eq!(paths.len(), 1);
    let actions: Vec<String> = read_lines(&paths[0])
        .iter()
        .filter(|line| line["k"] == "action")
        .map(|line| line["action"].as_str().expect("имя").to_owned())
        .collect();
    assert_eq!(
        actions,
        [
            "record_start",
            "record_pause",
            "record_resume",
            "photo_in_recording",
            "record_stop"
        ]
    );
}

#[test]
fn an_automatic_stop_is_written_with_its_reason_before_the_recording_stop_and_the_journal_closes() {
    let mut rig = failing_start_rig("auto-stop");
    try_start_system_mp4(&mut rig).expect("запись стартовала");
    // Место кончилось: сигнал прерывания, как его ставит наблюдатель места/нагрева.
    rig.recorder
        .interrupt_signal()
        .request_stop(VideoStopReason::StorageFullHardStop);

    let action = rig
        .recorder
        .poll_tick(shell_contract::thermal::ThermalStatus::None, None);
    let video_output::CoordinatorAction::NeedFinalize(reason) = action else {
        panic!("опрос обязан потребовать финализацию: {action:?}");
    };
    rig.recorder
        .stop_and_finalize(reason, rig.render.as_ref(), Duration::from_secs(5))
        .expect("стоп");

    assert!(rig.link.wait_until_idle(IDLE_TIMEOUT));
    let paths = journal_paths(&rig.journals);
    assert_eq!(paths.len(), 1);
    let lines = read_lines(&paths[0]);
    let order: Vec<String> = lines
        .iter()
        .filter_map(|line| {
            line["action"]
                .as_str()
                .or_else(|| line["event"].as_str())
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(
        order,
        ["record_start", "auto_stop", "record_stop"],
        "причина автостопа — до остановки"
    );
    let auto_stop = lines
        .iter()
        .find(|line| line["event"] == "auto_stop")
        .expect("автостоп");
    assert_eq!(auto_stop["reason"], "storage_full");
    assert_eq!(lines.last().expect("итог")["k"], "footer");
}

#[test]
fn a_platform_session_failure_on_the_system_mp4_path_is_written_once_as_a_muxer_failure() {
    let mut rig = failing_start_rig("muxer-failure");
    try_start_system_mp4(&mut rig).expect("запись стартовала");
    rig.platform.set_mid_stream_failure(Some(
        shell_contract::video_recorder::VideoRecorderFailure::EncoderFailedMidStream {
            reason: "аппаратный кодер завис".to_owned(),
        },
    ));

    // Опрос идёт каждый тик: отказ виден на каждом, а в журнале он один.
    for _ in 0..3 {
        rig.clock.advance_ms(1_200);
        let action = rig
            .recorder
            .poll_tick(shell_contract::thermal::ThermalStatus::None, None);
        assert!(
            matches!(action, video_output::CoordinatorAction::NeedFinalize(_)),
            "{action:?}"
        );
    }
    rig.platform.set_mid_stream_failure(None);
    rig.recorder
        .stop_and_finalize(
            VideoStopReason::EncoderOrMuxerError {
                detail: "аппаратный кодер завис".to_owned(),
            },
            rig.render.as_ref(),
            Duration::from_secs(5),
        )
        .expect("стоп");

    assert!(rig.link.wait_until_idle(IDLE_TIMEOUT));
    let paths = journal_paths(&rig.journals);
    let lines = read_lines(&paths[0]);
    let failures: Vec<&Value> = lines.iter().filter(|line| line["event"] == "muxer_failure").collect();
    assert_eq!(failures.len(), 1, "событие одно, хотя опросов три");
    assert_eq!(failures[0]["reason"], "session_failed");
    assert_eq!(lines.last().expect("итог")["k"], "footer");
}
