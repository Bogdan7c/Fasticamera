//! Дыра рекордера: синтетический писатель сцен такой не пишет (сцена версии 2 на ней кончается), поэтому дыра
//! вписывается в список кадров, а дальше идёт настоящая подача.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camera_contract::ids::CameraId;
use camera_contract::stream::ResolvedStream;
use camera_core::backend::{BackendEvent, BackendEventListener, BackendEventSink, DeviceGeneration, SessionGeneration};
use camera_source::{EndOfMaterial, NoticeBoard, NoticeKind};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, ViewfinderPacing, ViewfinderPoll};
use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};
use raw_series::scene::{SceneId, SceneStream};

use super::director::Director;
use super::playlist::Playlist;
use super::session::{FeedSource, Session, SessionStart};
use super::stage::{Notices, Stage};
use super::transport::{SceneTransport, TransportSetup};
use crate::config::ReplayConfig;
use crate::journal::{RunJournal, StreamRole};
use crate::material::{MaterialGap, SceneMaterial};
use crate::scene_time::SceneTime;
use crate::timeline::{LegKind, PlaybackTimeline};

#[path = "../../tests/playback_support/heap.rs"]
mod heap;

struct Ignored;

impl BackendEventListener for Ignored {
    fn deliver(&self, _event: BackendEvent) {}
}

#[test]
fn a_recorder_gap_is_named_with_its_reason_until_the_lap_ends() {
    let root = std::env::temp_dir().join(format!("feeder-recorder-gap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let plan = SyntheticScenePlan::plain(SceneId::new("gap").expect("имя"), 8);
    write_synthetic_scene(&root.join("scene"), &plan).expect("сцена пишется");
    let material = SceneMaterial::open(&root.join("scene")).expect("сцена открывается");

    let mut playlist = Playlist::of_stream(&material, SceneStream::Main);
    playlist.shots[3].gaps_before.push(MaterialGap::RecorderLost {
        frames: 2,
        reasons: vec![("QueueOverflow".to_owned(), 2)],
    });
    let director = Arc::new(Mutex::new(Director::new(
        Arc::new(playlist),
        EndOfMaterial::HoldLastFrame,
    )));
    let journal_path = root.join("replay.jsonl");
    let mut config = ReplayConfig::new(&journal_path);
    config.delivery_delay = Duration::from_millis(1);
    let time = SceneTime::running(5_000_000_000, config.clock_lead_in, config.clock_recheck_step);
    let journal = RunJournal::create(&journal_path, 64, Arc::clone(&time)).expect("журнал");
    let notices = Notices {
        board: NoticeBoard::default(),
        journal: journal.clone(),
    };
    let transport = SceneTransport::new(TransportSetup {
        at_end: EndOfMaterial::HoldLastFrame,
        frames_total: 8,
        recorded_fps: 60.0,
        speed_limits: config.speed_limits.clone(),
        time: Arc::clone(&time),
        journal: journal.clone(),
    });
    let timeline = PlaybackTimeline::default();
    let stage = Arc::new(
        Stage::new(
            config,
            notices.clone(),
            time,
            timeline.clone(),
            Arc::new(transport),
            Arc::new(heap::HeapMemory::default()),
            BackendEventSink::new(Arc::new(Ignored)),
        )
        .expect("общие части"),
    );
    let stream = RawFrameStream::new(RawFrameStreamConfig::default());
    stream.set_viewfinder_pacing(ViewfinderPacing::EveryFrame);
    let passport = &material.runs(SceneStream::Main)[0].passport;
    let asked = ResolvedStream {
        camera: passport.camera.clone(),
        raw_format: passport.raw_format,
        buffer_size: passport.buffer_size,
        readout: passport.readout,
        frame_rate: passport.frame_rate,
    };
    let session = Session::start(
        &stage,
        SessionStart {
            role: StreamRole::Primary,
            camera: CameraId::new("2").expect("камера"),
            generation: SessionGeneration(1),
            producer: stream.producer(),
            source: Arc::new(FeedSource {
                material,
                stream: SceneStream::Main,
                director,
            }),
            index: 0,
            source_camera: CameraId::new("2").expect("камера"),
            device: DeviceGeneration(1),
            stream: asked,
        },
    )
    .expect("сессия");
    session.control.change(|orders| orders.requesting = true);

    let viewfinder = stream.viewfinder();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut frames = 0;
    while frames < 8 {
        if let ViewfinderPoll::NewFrame(lease) = viewfinder.poll_for_vsync(Instant::now()) {
            frames += 1;
            lease.release_unused();
        }
        assert!(Instant::now() < deadline, "пришло только {frames}");
        std::thread::sleep(Duration::from_micros(500));
    }
    // Материал кончился: дальше идёт стоп-кадр — отрезок, на котором время сцены стоит на последнем кадре.
    let still = loop {
        if let Some(leg) = timeline
            .current()
            .filter(|leg| matches!(leg.kind, LegKind::Still { .. }))
        {
            break leg;
        }
        assert!(Instant::now() < deadline, "стоп-кадр не начался");
        std::thread::sleep(Duration::from_millis(1));
    };
    std::thread::sleep(Duration::from_millis(30));
    let later = timeline.current().expect("отрезок");
    assert_eq!(
        (later.id, later.scene_start_ns, later.pc_end_ns),
        (still.id, still.scene_start_ns, None),
        "стоп-кадр один и тот же"
    );
    drop(session);
    journal.flush();

    let notice = notices
        .board
        .snapshot()
        .into_iter()
        .find(|notice| notice.key.as_str() == "recorder_lost")
        .expect("пометка о дыре");
    assert_eq!(notice.kind, NoticeKind::NotComparable);
    assert!(notice.text.contains("2 кадров"), "{}", notice.text);
    let text = std::fs::read_to_string(&journal_path).expect("журнал прогона");
    let gap: serde_json::Value = text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("JSON"))
        .find(|line| line["kind"] == "gap")
        .expect("строка дыры");
    assert_eq!(gap["cause"], "recorder_lost");
    assert_eq!(gap["before_index"], 3);
    assert_eq!(gap["reasons"][0][0], "QueueOverflow");
    // Ошибку уборки временной папки показать некому, а тест уже решён.
    let _ = std::fs::remove_dir_all(&root);
}
