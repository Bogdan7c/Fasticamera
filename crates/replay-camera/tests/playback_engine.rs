//! Настоящий движок камеры над проигрывателем: витки, смена объектива с откатом и тап, который не выдумывает фокус.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;

use std::sync::Arc;
use std::time::Duration;

use camera_contract::control::CaptureIntent;
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_contract::three_a::SensorPoint;
use camera_core::config::CameraEngineConfig;
use camera_core::event::CameraEvent;
use camera_core::handle::CameraHandle;
use camera_core::runtime::{CameraRuntime, ShutdownReport};
use camera_core::status::AppPresence;
use camera_core::three_a_status::FocusOutcome;
use camera_source::{CameraSource, EndOfMaterial, FrameMemory, SourceFrames};
use playback_support::*;
use raw_frame_stream::RawFrameStream;
use raw_series::InterruptionCause;
use raw_series::scene::synthetic::SyntheticAct;
use replay_camera::device::VirtualDevicePlan;
use replay_camera::open_scene_source;

/// Приложение в миниатюре: движок, источник и поток кадров.
struct App {
    runtime: Option<CameraRuntime>,
    camera: CameraHandle,
    stream: RawFrameStream,
    source: Arc<dyn CameraSource>,
    events: Vec<CameraEvent>,
    seen: Vec<Seen>,
}

impl App {
    fn new(scene: &Scene, at_end: EndOfMaterial) -> Self {
        let journal = scene.root.0.join("replay.jsonl");
        let mut settings = config(&journal);
        settings.at_end = at_end;
        let source = open_scene_source(&VirtualDevicePlan::single(scene.directory()), settings).expect("сцена");
        let stream = every_frame_stream();
        let secondary = every_frame_stream();
        let factory = source.backend(SourceFrames {
            primary: stream.producer(),
            secondary: secondary.producer(),
            memory: Arc::new(HeapMemory::default()) as Arc<dyn FrameMemory>,
        });
        let (runtime, camera) =
            CameraRuntime::spawn(CameraEngineConfig::default(), AppPresence::Foreground, factory).expect("движок");
        Self {
            runtime: Some(runtime),
            camera,
            stream,
            source,
            events: Vec::new(),
            seen: Vec::new(),
        }
    }

    /// Один кадр цикла приложения: забрать кадр экрана и события движка.
    fn pump(&mut self) {
        self.seen.extend(take(&self.stream.viewfinder()));
        self.events.extend(self.camera.drain_events(64));
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        wait_for(what, || {
            self.pump();
            done(self).then_some(())
        });
    }

    fn start(&mut self) {
        self.camera.open(CameraTarget::Role(LensRole::Wide)).expect("команда");
        self.camera
            .configure(StreamMode {
                raw_format: RawFormat::Raw10,
                readout: ReadoutAspect::FourByThree,
                frame_rate: TargetFrameRate::new(60).unwrap(),
            })
            .expect("команда");
        self.camera.start_streaming(CaptureIntent::Preview).expect("команда");
    }

    fn streaming_camera(&self) -> Option<String> {
        match self.camera.status().state {
            camera_core::state::CameraState::Streaming { stream } => Some(stream.stream.camera.to_string()),
            _ => None,
        }
    }

    fn shutdown(mut self) {
        let report = self
            .runtime
            .take()
            .expect("движок запущен")
            .shutdown(Duration::from_secs(2));
        assert_eq!(report, ShutdownReport::Stopped);
    }
}

#[test]
fn on_the_third_lap_the_engine_works_as_on_the_first() {
    let scene = scene("engine-laps", plain(30));
    let mut app = App::new(&scene, EndOfMaterial::Repeat);
    app.start();

    // Движок разбирает ответы на своём потоке: кадр на экране может опередить счёт движка.
    app.until("три витка", |app| {
        app.seen.len() >= 90 && app.camera.status().stream.results_completed >= 90
    });
    let status = app.camera.status();
    assert_eq!(app.streaming_camera().as_deref(), Some("2"));
    assert_eq!(status.counters.recovery_attempts, 0);
    assert_eq!(status.counters.sessions_configured, 1);
    assert_eq!(status.counters.stale_backend_events, 0);
    assert_eq!(status.stream.timestamps_out_of_order, 0);
    assert!(app.source.transport().expect("управление").status().lap >= 3);

    // И на третьем витке команды исполняются.
    app.camera.stop_streaming().expect("команда");
    app.until("поток остановлен", |app| {
        app.streaming_camera().is_none()
    });
    let shown = app.seen.len();
    app.camera.start_streaming(CaptureIntent::Preview).expect("команда");
    app.until("поток снова идёт", |app| app.seen.len() >= shown + 10);
    app.shutdown();
}

#[test]
fn a_lens_without_a_recording_rolls_back_and_a_recorded_one_shows_its_frames() {
    let acts = vec![
        SyntheticAct::Frames(60),
        SyntheticAct::SwitchCamera {
            camera: "3",
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        },
        SyntheticAct::Frames(60),
    ];
    let scene = scene("engine-lenses", acts);
    let mut app = App::new(&scene, EndOfMaterial::Repeat);
    app.start();
    app.until("основная камера", |app| app.seen.len() >= 5);

    app.camera.switch_to(LensRole::Tele).expect("команда");
    app.until("отказ телевика", |app| {
        app.events
            .iter()
            .any(|event| matches!(event, CameraEvent::LensSwitchFailed { .. }))
    });
    app.until("откат на прежнюю", |app| {
        app.streaming_camera().as_deref() == Some("2")
    });
    let shown = app.seen.len();
    app.until("кадры идут", |app| app.seen.len() >= shown + 5);
    assert_eq!(app.seen.last().expect("кадр").camera, "2");

    app.camera.switch_to(LensRole::UltraWide).expect("команда");
    app.until("кадры сверхширокой", |app| {
        app.seen.last().is_some_and(|frame| frame.camera == "3")
    });
    assert_eq!(app.streaming_camera().as_deref(), Some("3"));
    app.shutdown();
}

#[test]
fn a_tap_is_answered_at_once_and_never_reports_focus() {
    let scene = scene("engine-tap", plain(120));
    let mut app = App::new(&scene, EndOfMaterial::Repeat);
    app.start();
    app.until("поток", |app| app.seen.len() >= 5);

    let started = std::time::Instant::now();
    app.camera.focus_and_expose_at(SensorPoint::CENTER).expect("команда");
    app.until("итог тапа", |app| {
        app.events
            .iter()
            .any(|event| matches!(event, CameraEvent::FocusSettled { .. }))
    });

    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    let outcomes: Vec<FocusOutcome> = app
        .events
        .iter()
        .filter_map(|event| match event {
            CameraEvent::FocusSettled { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .collect();
    assert_eq!(outcomes, [FocusOutcome::TriggerNotDelivered]);
    // Камера после отказа работает дальше.
    let shown = app.seen.len();
    app.until("кадры идут", |app| app.seen.len() >= shown + 10);
    assert_eq!(app.camera.status().counters.recovery_attempts, 0);
    app.shutdown();
}
