//! Сессия записи на ПК у самого порта `shell-contract`: отказы, смерть и зависание кодера, порядок пакетов
//! пошагового прогона, запись журнала о пакетах, свободное место и разрешения. Нужны `ffmpeg` и видеокарта с VAAPI.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod recorder_support;

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use camera_source::NoticeKind;
use desktop_platform::recorder::{
    DesktopRecorderConfig, DesktopVideoRecorder, ENCODER_NOTICE_KEY, FreeSpace, RecordingState,
};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::event::ShellEvent;
use shell_contract::permission::AudioPermission;
use shell_contract::ready_frame::{ReadyFramePixels, ReadyFrameReceiver, WhenBuffersAreTaken};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};
use shell_contract::video_recorder::{
    AudioPacketPoll, PacketJournalBackend, PacketJournaling, VideoAudioTrackSpec, VideoCodecKind, VideoOutputTarget,
    VideoPacketPoll, VideoRecorderColor, VideoRecorderFailure, VideoRecorderRuntimeState, VideoRecorderService,
    VideoRecorderSession, VideoRecorderSpec,
};

use recorder_support::{FIRST_PTS_NS, FRAME_PERIOD_NS, Folder, Frames, Stand, shipped_config, spec, stand};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
/// Сколько настоящего времени тест ждёт того, что обязано случиться быстро.
const PATIENCE: Duration = Duration::from_secs(20);

fn open(recorder: &DesktopVideoRecorder, spec: &VideoRecorderSpec) -> Box<dyn VideoRecorderSession> {
    match recorder.open(spec) {
        Ok(session) => session,
        Err(error) => panic!("запись не открылась: {error}"),
    }
}

fn refusal(recorder: &DesktopVideoRecorder, spec: &VideoRecorderSpec) -> String {
    match recorder.open(spec) {
        Ok(_) => panic!("запись обязана была не открыться: {spec:?}"),
        Err(VideoRecorderFailure::EncoderStartFailed { reason }) => reason,
        Err(other) => panic!("не тот вид отказа: {other:?}"),
    }
}

fn receiver(session: &mut Box<dyn VideoRecorderSession>) -> std::sync::Arc<dyn ReadyFrameReceiver> {
    let surface = session.take_input_surface().expect("поверхность кодера");
    assert!(session.take_input_surface().is_none(), "поверхность отдаётся один раз");
    surface.ready_frame_receiver().expect("приёмник готовых кадров")
}

/// Программа вместо `ffmpeg`: сценарий оболочки в своей папке.
struct FakeFfmpeg {
    folder: Folder,
}

impl FakeFfmpeg {
    /// `after_probe` — что делать со вторым и следующими запусками (первый запуск — проба — идёт в настоящий
    /// `ffmpeg`). Каждый запуск пишет свой номер процесса в файл `pids`.
    fn new(label: &str, first: &str, after_probe: &str) -> Self {
        let folder = Folder::new(label);
        let path = folder.0.join("ffmpeg");
        let script = format!(
            "#!/bin/sh\necho $$ >> \"$0.pids\"\nif [ ! -e \"$0.probed\" ]; then : > \"$0.probed\"; {first}\nfi\n{after_probe}\n"
        );
        std::fs::write(&path, script).expect("сценарий записан");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("сценарий исполняемый");
        // Соседний тест мог в этот миг порождать процесс и унаследовать открытый на запись файл сценария.
        for _ in 0..200 {
            match std::process::Command::new(&path).arg("-version").output() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    thread::sleep(Duration::from_millis(5));
                }
                _ => break,
            }
        }
        for leftover in ["ffmpeg.probed", "ffmpeg.pids"] {
            let _the_check_run_left_marks = std::fs::remove_file(folder.0.join(leftover));
        }
        Self { folder }
    }

    fn config(&self) -> DesktopRecorderConfig {
        let mut config = shipped_config();
        config.ffmpeg_program = self.folder.0.join("ffmpeg").display().to_string();
        config
    }

    /// Номера процессов всех запусков.
    fn pids(&self) -> Vec<u32> {
        std::fs::read_to_string(self.folder.0.join("ffmpeg.pids"))
            .expect("запуски были")
            .lines()
            .map(|line| line.parse().expect("номер процесса"))
            .collect()
    }

    /// Ни работающих, ни зомби.
    fn assert_no_processes_left(&self) {
        for pid in self.pids() {
            assert!(!Path::new(&format!("/proc/{pid}")).exists(), "процесс {pid} остался");
        }
    }
}

const REAL: &str = "exec ffmpeg \"$@\"";

#[test]
fn what_the_pc_encoder_cannot_do_is_refused_at_open_with_a_reason_and_leaves_nothing() {
    let stand = stand("refusals", shipped_config());
    let refused = |change: &dyn Fn(&mut VideoRecorderSpec)| {
        let mut spec = spec("no.mov");
        change(&mut spec);
        refusal(&stand.recorder, &spec)
    };
    // Меньше наименьшего кадра кодера VAAPI: отказывает сама проба, причина — слова ffmpeg.
    let tiny = refused(&|spec| {
        spec.width = 64;
        spec.height = 64;
    });
    assert!(
        tiny.contains("кодер ПК не открылся для Hevc Nv12 64x64 @ 30") && tiny.contains("constraints"),
        "{tiny}"
    );
    let h264_hdr = refused(&|spec| {
        spec.codec = VideoCodecKind::H264;
        spec.color = VideoRecorderColor::Hdr10Hlg;
    });
    assert!(h264_hdr.contains("H.264"), "{h264_hdr}");
    let system = refused(&|spec| spec.audio = VideoAudioTrackSpec::Disabled);
    assert!(system.contains("системного муксера"), "{system}");
    let saf = refused(&|spec| {
        spec.target = VideoOutputTarget::SafTree {
            tree_uri: "content://tree".to_owned(),
            display_name: "a.mov".to_owned(),
            mime_type: "video/quicktime".to_owned(),
            is_removable_usb: false,
        };
    });
    assert!(saf.contains("SAF"), "{saf}");

    assert_eq!(stand.media.files(), Vec::<String>::new());
    assert!(
        stand.log.reports().is_empty(),
        "несостоявшаяся запись в отчётах не числится"
    );
    let calls = stand.calls();
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|call| *call == ("open".to_owned(), "failed".to_owned())),
        "{calls:?}"
    );
    let notices = stand.notices.snapshot();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].key.as_str(), ENCODER_NOTICE_KEY);
    assert_eq!(notices[0].kind, NoticeKind::Unavailable);

    // Удачное открытие снимает пометку.
    drop(open(&stand.recorder, &spec("yes.mov")));
    assert!(stand.notices.snapshot().is_empty());
}

#[test]
fn a_missing_program_is_named_and_a_failed_probe_is_tried_again_next_time() {
    let mut config = shipped_config();
    config.ffmpeg_program = "/nonexistent/ffmpeg".to_owned();
    let absent = stand("absent", config);
    let reason = refusal(&absent.recorder, &spec("a.mov"));
    assert!(reason.contains("не найдена"), "{reason}");

    let flaky = FakeFfmpeg::new("flaky", "echo 'driver is busy' >&2; exit 1", REAL);
    let stand = stand("flaky-stand", flaky.config());
    let reason = refusal(&stand.recorder, &spec("a.mov"));
    assert!(reason.contains("driver is busy"), "{reason}");
    drop(open(&stand.recorder, &spec("b.mov")));
    assert_eq!(stand.media.files(), Vec::<String>::new(), "брошенная сессия без файла");
    flaky.assert_no_processes_left();
}

/// Ждёт, пока сессия сообщит о сбое.
fn failure_of(session: &dyn VideoRecorderSession) -> String {
    let (ticks, clock) = mpsc::channel::<()>();
    for _ in 0..4_000 {
        if let VideoRecorderRuntimeState::Failed(failure) = session.poll_state() {
            drop(ticks);
            return failure.to_string();
        }
        let _no_one_sends = clock.recv_timeout(Duration::from_millis(5));
    }
    panic!("сбой кодера не замечен");
}

#[test]
fn an_encoder_dying_mid_recording_releases_frames_fails_with_its_words_and_leaves_nothing() {
    // Второй запуск читает несколько кадров и падает.
    let dying = FakeFfmpeg::new(
        "dying",
        REAL,
        "head -c 2000000 > /dev/null; echo 'VAAPI context lost' >&2; exit 3",
    );
    let stand = stand("dying-stand", dying.config());
    let mut session = open(&stand.recorder, &spec("dead.mov"));
    let receiver = receiver(&mut session);
    let frames = Frames::default();
    for present_id in 1..=30 {
        receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, present_id));
    }
    let reason = failure_of(session.as_ref());
    assert!(reason.contains("VAAPI context lost"), "{reason}");
    // Рендер не встаёт: и новые кадры отпускаются.
    receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, 31));
    let error = session.poll_video_packet(Duration::ZERO).expect_err("пакетов не будет");
    assert!(error.to_string().contains("VAAPI context lost"), "{error}");
    session.signal_video_end_of_stream().expect("сигнал конца");
    assert!(session.publish_mov_draft(0).is_err(), "обрывок не публикуется");
    session.abort();
    drop(receiver);
    assert_eq!(frames.held.load(Ordering::SeqCst), 0, "все кадры отпущены");
    assert_eq!(stand.media.files(), Vec::<String>::new());
    assert_eq!(stand.log.reports()[0].state, RecordingState::Aborted);
    assert_eq!(stand.calls().last(), Some(&("abort".to_owned(), "failed".to_owned())));
    dying.assert_no_processes_left();
}

#[test]
fn an_encoder_that_stops_reading_is_killed_by_abort_together_with_the_queued_frames() {
    let hung = FakeFfmpeg::new("hung", REAL, "exec sleep 600");
    let stand = stand("hung-stand", hung.config());
    let mut session = open(&stand.recorder, &spec("hung.mov"));
    let receiver = receiver(&mut session);
    let frames = Frames::default();
    for present_id in 1..=20 {
        receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, present_id));
    }
    let (done, finished) = mpsc::channel();
    let aborting = thread::spawn(move || {
        session.abort();
        drop(receiver);
        done.send(()).expect("тест ждёт");
    });
    finished
        .recv_timeout(PATIENCE)
        .expect("отмена не зависла на полной трубе");
    aborting.join().expect("поток отмены");
    assert_eq!(frames.held.load(Ordering::SeqCst), 0);
    assert_eq!(stand.media.files(), Vec::<String>::new());
    hung.assert_no_processes_left();
}

/// Рендер не отдал ни кадра: запись кончается отказом, который называет именно это, а не пустым «успешным» файлом.
#[test]
fn a_recording_without_a_single_frame_is_refused_in_words_and_leaves_nothing() {
    let stand = stand("no-frames", shipped_config());
    let mut session = open(&stand.recorder, &spec("empty.mp4"));
    let _receiver = receiver(&mut session);
    session.signal_video_end_of_stream().expect("конец видео объявлен");

    let reason = match session.poll_video_packet(PATIENCE) {
        Err(VideoRecorderFailure::EncoderFailedMidStream { reason }) => reason,
        other => panic!("ждали отказ записи, получили {other:?}"),
    };
    assert_eq!(reason, "рендер не отдал кодеру ни одного кадра");
    session.abort();
    assert_eq!(stand.media.files(), Vec::<String>::new());
}

#[test]
fn fewer_packets_than_frames_and_a_frame_of_a_wrong_size_are_errors_with_numbers() {
    // Кодер получает только пять кадров из поданных тридцати.
    let lossy = FakeFfmpeg::new("lossy", REAL, "head -c 1728000 | ffmpeg \"$@\"; cat > /dev/null");
    let lossy_stand = stand("lossy-stand", lossy.config());
    let mut session = open(&lossy_stand.recorder, &spec("lossy.mov"));
    let frames = Frames::default();
    let receiver_of_lossy = receiver(&mut session);
    for present_id in 1..=30 {
        receiver_of_lossy.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, present_id));
    }
    session.signal_video_end_of_stream().expect("конец");
    let error = loop {
        match session.poll_video_packet(PATIENCE) {
            Ok(VideoPacketPoll::Packet(_)) => {}
            Ok(other) => panic!("поток не должен кончиться штатно: {other:?}"),
            Err(error) => break error.to_string(),
        }
    };
    assert!(error.contains("5 пакетов на 30 кадров"), "{error}");
    session.abort();

    let normal = stand("wrong-size", shipped_config());
    let mut session = open(&normal.recorder, &spec("wrong.mov"));
    let receiver = receiver(&mut session);
    receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT - 2, 1));
    let reason = failure_of(session.as_ref());
    assert!(
        reason.contains("640x358") && reason.contains("ждали 640x360"),
        "{reason}"
    );
}

/// Что сессия отдала после каждого кадра.
#[derive(Debug, PartialEq, Eq)]
struct Handed {
    after_frame: u32,
    track: &'static str,
    pts_us: i64,
    payload: Vec<u8>,
}

/// Запись под очередью ходов: кадры и звук подаются по одному, после каждого пакеты забираются до `Empty`.
/// `jitter` добавляет настоящие паузы, меняющие момент прихода пакетов от `ffmpeg`.
fn stepped_run(label: &str, frames_total: u32, jitter: bool) -> Vec<Handed> {
    let stand = stand(label, shipped_config());
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(
        time,
        TurnLimits {
            longest_turn: Duration::from_secs(60),
            most_rounds: 1000,
        },
    );
    let _dismiss = DismissOnDrop(std::sync::Arc::clone(&table));
    let recorder = stand.recorder;
    let seated = table
        .spawn("stepped-recording", move || {
            let mut spec = spec("stepped.mp4");
            spec.audio = VideoAudioTrackSpec::ExternalRustMp4Aac {
                sample_rate_hz: 48_000,
                channel_count: 2,
                bitrate_bps: 128_000,
            };
            let mut session = open(&recorder, &spec);
            let receiver = receiver(&mut session);
            assert!(
                matches!(receiver.request().when_taken, WhenBuffersAreTaken::WaitAtMost(_)),
                "в пошаговом прогоне кадры не теряются"
            );
            let audio = session.audio_pcm_queue().expect("очередь звука");
            let frames = Frames::default();
            let mut handed = Vec::new();
            let drain = |session: &dyn VideoRecorderSession, after_frame: u32, handed: &mut Vec<Handed>| {
                let mut ended = [false, false];
                loop {
                    match session.poll_video_packet(Duration::ZERO).expect("видео") {
                        VideoPacketPoll::Packet(packet) => handed.push(Handed {
                            after_frame,
                            track: if packet.is_config { "video config" } else { "video" },
                            pts_us: packet.pts_us,
                            payload: packet.payload,
                        }),
                        VideoPacketPoll::Empty => break,
                        VideoPacketPoll::EndOfStream => {
                            ended[0] = true;
                            break;
                        }
                    }
                }
                loop {
                    match session.poll_audio_packet(Duration::ZERO).expect("звук") {
                        AudioPacketPoll::Packet(packet) => handed.push(Handed {
                            after_frame,
                            track: if packet.is_config { "audio config" } else { "audio" },
                            pts_us: packet.pts_us,
                            payload: packet.payload,
                        }),
                        AudioPacketPoll::Empty => break,
                        AudioPacketPoll::EndOfStream => {
                            ended[1] = true;
                            break;
                        }
                    }
                }
                ended
            };
            for present_id in 1..=frames_total {
                receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, present_id));
                // 1600 отсчётов стерео — ровно кадр видео.
                let pcm: Vec<u8> = (0..1600_u32)
                    .flat_map(|index| {
                        let sample = (((present_id * 1600 + index) % 96) as i16 - 48) * 200;
                        [sample.to_le_bytes(), sample.to_le_bytes()].concat()
                    })
                    .collect();
                let pts_us = (FIRST_PTS_NS + i64::from(present_id - 1) * FRAME_PERIOD_NS) / 1_000;
                audio.queue_pcm(&pcm, pts_us).expect("звук принят");
                if jitter {
                    thread::sleep(Duration::from_millis(u64::from(present_id * 7 % 23)));
                }
                drain(session.as_ref(), present_id, &mut handed);
            }
            audio.signal_eos();
            session.signal_video_end_of_stream().expect("конец");
            let ended = drain(session.as_ref(), 0, &mut handed);
            assert_eq!(
                ended,
                [true, true],
                "после конца записи пакеты дожидаются до конца потока"
            );
            session.abort();
            handed
        })
        .expect("участник");
    table.settle().expect("прогон");
    seated.join().expect("участник без паники")
}

#[test]
fn stepped_runs_hand_out_the_same_packets_after_the_same_frames_however_slow_the_encoder_is() {
    let frames = 40;
    let quick = stepped_run("stepped-quick", frames, false);
    let slow = stepped_run("stepped-slow", frames, true);
    let shape = |run: &[Handed]| -> Vec<(u32, &str, i64, usize)> {
        run.iter()
            .map(|h| (h.after_frame, h.track, h.pts_us, h.payload.len()))
            .collect()
    };
    assert_eq!(shape(&quick), shape(&slow), "порядок и моменты пакетов повторяются");
    assert!(quick == slow, "байты пакетов повторяются");

    let video: Vec<&Handed> = quick.iter().filter(|h| h.track == "video").collect();
    assert_eq!(video.len(), frames as usize);
    let lead = shipped_config().packet_lead_frames.get();
    for (number, packet) in (1..).zip(&video) {
        let due = if number + lead <= frames { number + lead } else { 0 };
        assert_eq!(packet.after_frame, due, "пакет {number} — после кадра {due}");
    }
    assert_eq!(quick.iter().filter(|h| h.track == "video config").count(), 1);
    assert_eq!(quick.iter().filter(|h| h.track == "audio config").count(), 1);
    let audio = quick.iter().filter(|h| h.track == "audio").count() as u32;
    // 40 кадров по 1600 отсчётов плюс задержка кодера — не меньше 64 пакетов по 1024.
    assert!((64..=66).contains(&audio), "пакетов звука {audio}");
    assert!(
        quick.iter().any(|h| h.track == "audio" && h.after_frame != 0),
        "звук идёт и по ходу записи"
    );
}

#[test]
fn every_packet_handed_to_the_muxer_is_journaled_without_invented_timings() {
    let journal_folder = Folder::new("packets-journal");
    let service = frame_journal::JournalService::new(
        frame_journal::JournalConfig {
            drain_interval_ms: 5,
            flush_interval_ms: 20,
            ..frame_journal::JournalConfig::default()
        },
        frame_journal::JournalDirectory::new(&journal_folder.0),
    )
    .expect("служба журнала");
    service.set_desired(frame_journal::JournalDesired::enabled(
        frame_journal::LayerSet::empty().with(frame_journal::JournalLayer::SpeedEncoder),
    ));
    let frame_journal::BeginOutcome::Started { path } = service.begin_recording(journal_start()) else {
        panic!("журнал записи не открылся");
    };
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(9_000));
    let Stand {
        media: _media,
        recorder,
        ..
    } = stand("packets", shipped_config());
    let recorder = recorder.with_packet_journal(service.sink(), time);
    let mut spec = spec("journaled.mov");
    spec.packet_journal = PacketJournaling::PacketsAndTiming;
    spec.packet_journal_backend = PacketJournalBackend::RustMov;
    let mut session = open(&recorder, &spec);
    let receiver = receiver(&mut session);
    let frames = Frames::default();
    for present_id in 1..=4 {
        receiver.accept(frames.frame(ReadyFramePixels::Nv12, WIDTH, HEIGHT, present_id));
    }
    session.signal_video_end_of_stream().expect("конец");
    while let VideoPacketPoll::Packet(_) = session.poll_video_packet(PATIENCE).expect("пакеты") {}
    session.abort();
    assert!(matches!(
        service.end_recording(frame_journal::RecordingJournalEnd::now()),
        frame_journal::EndOutcome::Finished(_)
    ));

    let outputs: Vec<serde_json::Value> = std::fs::read_to_string(path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("JSON"))
        .filter(|line| line["k"] == "encoder_output")
        .collect();
    assert_eq!(
        outputs.len(),
        4,
        "по записи на пакет кадра, пакет конфигурации не в счёт"
    );
    for (index, line) in (0..).zip(&outputs) {
        assert_eq!(line["raw_pts_us"], (FIRST_PTS_NS + index * FRAME_PERIOD_NS) / 1_000);
        assert_eq!(line["backend"], "rust_mov");
        assert_eq!(line["write_mode"], "decoupled");
        assert_eq!(line["dequeued_ns"], 9_000, "время — из порта часов приложения");
        assert_eq!(line.get("dequeue_wait_ns").is_some(), index > 0);
        for absent in ["busy_ns", "release_ns", "handoff_wait_ns", "queue_depth"] {
            assert!(line.get(absent).is_none(), "{absent} на ПК не меряется: {line}");
        }
    }
}

fn journal_start() -> frame_journal::RecordingJournalStart {
    frame_journal::RecordingJournalStart {
        app: frame_journal::AppInfo {
            version: "0.1.0".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: frame_journal::DeviceInfo { model: "pc".to_owned() },
        mode: frame_journal::RecordingMode::Video,
        video: frame_journal::VideoInfo {
            file_name: "journaled.mov".to_owned(),
            container: "mov".to_owned(),
            muxer_backend: "rust_mov".to_owned(),
            width: WIDTH,
            height: HEIGHT,
            fps: 30.0,
            codec: "hevc".to_owned(),
            dynamic_range: "sdr8_rec709".to_owned(),
            stabilization: "off".to_owned(),
        },
        settings: frame_journal::SettingsSnapshot::new(),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

#[test]
fn sound_permission_follows_the_source_and_free_space_is_asked_where_the_file_goes() {
    let stand = stand("permission", shipped_config());
    assert!(stand.recorder.has_audio_permission());
    stand.recorder.request_audio_permission();
    assert!(matches!(
        stand.events.try_recv(),
        Ok(ShellEvent::AudioPermission(AudioPermission::Granted))
    ));

    // Папки записи ещё нет: место берётся с диска ближайшей существующей папки, а не отвечается отказом.
    let target = spec("x.mov").target;
    let free = stand.recorder.available_space_bytes(&target).expect("диск измерен");
    let df = std::process::Command::new("df")
        .args(["--output=avail", "--block-size=1"])
        .arg(&stand.media.0)
        .output()
        .expect("df запускается");
    let measured: u64 = String::from_utf8_lossy(&df.stdout)
        .lines()
        .nth(1)
        .and_then(|line| line.trim().parse().ok())
        .expect("df ответил числом байт");
    assert!(free.abs_diff(measured) <= measured / 10, "{free} против {measured}");

    let declared = stand.recorder.with_free_space(FreeSpace::Declared(7));
    assert_eq!(declared.available_space_bytes(&target).expect("объявлено"), 7);
}

/// Сценарии пишут рабочий файл с постоянным именем: он лежит в папке приложения, а не там, откуда запустили процесс, и
/// следующая запись его заменяет. Склад роликов владельца при этом не трогается.
#[test]
fn a_working_file_with_a_fixed_name_lives_in_the_private_folder_and_is_replaced() {
    const NAME: &str = "working-file.mp4";
    let stand = stand("working-file", shipped_config());
    let (media, private) = (&stand.media, &stand.private);
    let frames = Frames::default();
    let mut sizes = Vec::new();
    for frame_count in [2, 12] {
        let mut session = stand
            .recorder
            .open(&VideoRecorderSpec {
                target: VideoOutputTarget::FilePath { path: NAME.to_owned() },
                ..spec(NAME)
            })
            .expect("запись открыта");
        let surface = session.take_input_surface().expect("поверхность");
        let receiver = surface.ready_frame_receiver().expect("приёмник");
        for present_id in 1..=frame_count {
            receiver.accept(frames.frame(ReadyFramePixels::Nv12, 640, 360, present_id));
        }
        drop((surface, receiver));
        let mut file = session.take_mov_output_file().expect("файл муксера");
        session.signal_video_end_of_stream().expect("конец потока");
        let mut written = 0;
        loop {
            match session.poll_video_packet(PATIENCE).expect("пакет") {
                VideoPacketPoll::Packet(packet) => {
                    file.write_all(&packet.payload).expect("байты записаны");
                    written += packet.payload.len() as u64;
                }
                VideoPacketPoll::Empty => {}
                VideoPacketPoll::EndOfStream => break,
            }
        }
        drop(file);
        session.publish_mov_draft(written).expect("файл опубликован");
        assert_eq!(private.files(), [NAME], "один файл, без черновиков");
        let on_disk = std::fs::metadata(private.0.join(NAME)).expect("файл на месте").len();
        assert_eq!(on_disk, written, "на диске именно эта запись");
        sizes.push(on_disk);
    }
    assert_ne!(sizes[0], sizes[1], "вторая запись заменила первую");
    assert_eq!(media.files(), Vec::<String>::new());
}
