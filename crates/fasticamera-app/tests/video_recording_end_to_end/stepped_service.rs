//! Служба видеозаписи за очередью ходов пошагового водителя (`sim-10`): часы стоят между шагами, поток службы
//! работает только по ходу, и сколько бы настоящего времени ни отнимал рендер, команды дают одни и те же события в
//! одном и том же шаге. Проверяется результат прогона (события, команды рендера, обращения к платформе), а не вызовы.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use camera_screen::effect::VideoRecordingKind;
use camera_screen::video::PreviewArmCause;
use camera_screen::{VideoRecorderEvent, VideoScreenIntent};
use fasticamera::camera_screen_service::SilentShutterSound;
use fasticamera::camera_screen_video::{ScreenVideoMode, VideoPortContext, VideoScreenPort};
use fasticamera::gpu_services::{RenderObservation, RenderStatusSource};
use fasticamera::video_control::{
    VideoControlPort, VideoControlService, VideoControlShutdown, VideoControlTiming, VideoRecorderDriver,
};
use fasticamera::video_recording::ProductVideoRecorder;
use fasticamera::viewfinder_control::{ControlDelivery, RenderControl};
use render_loop::viewfinder::VideoProbeCommand;
use settings_contract::VideoSettings;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};
use video_contract::{VideoDeviceLimits, VideoStopReason};

use super::fakes::{FakeRender, FakeShellPlatform, RecordingPlatformBridge};

/// Настоящая задержка рендера: псевдослучайная последовательность от зерна, меняющая только скорость прогона.
struct Jitter(AtomicU64);

impl Jitter {
    fn stall(&self) {
        let next = self
            .0
            .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
            .wrapping_mul(0xBF58_476D_1CE4_E5B9);
        thread::sleep(Duration::from_micros((next >> 32) % 3_000));
    }
}

struct SlowRender {
    inner: Arc<FakeRender>,
    jitter: Jitter,
}

impl RenderControl for SlowRender {
    fn adjust(&self, adjustment: fasticamera::viewfinder_control::RenderAdjustment) -> ControlDelivery {
        self.inner.adjust(adjustment)
    }

    fn ui_overlay(&self, command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        self.inner.ui_overlay(command)
    }

    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        self.jitter.stall();
        self.inner.video_probe(command)
    }
}

impl RenderStatusSource for SlowRender {
    fn observe(&self) -> RenderObservation {
        self.jitter.stall();
        self.inner.observe()
    }
}

/// Что увидел экран и платформа за один прогон.
#[derive(Debug, PartialEq, Eq)]
struct RunLog {
    /// `номер шага: событие/снимок` — в порядке получения экраном.
    screen: Vec<String>,
    render_commands: String,
    platform_events: Vec<String>,
}

const STEP: Duration = Duration::from_millis(10);
const STEPS_PER_COMMAND: usize = 40;

struct Driver {
    table: Arc<TurnTable>,
    time: Arc<ManualTimeSource>,
    port: VideoControlPort,
    step: usize,
    screen: Vec<String>,
    events: Vec<VideoRecorderEvent>,
}

impl Driver {
    fn advance(&mut self) {
        self.time.advance(STEP);
        self.table.settle().expect("служба успокаивается");
        self.step += 1;
        let update = self.port.poll_updates();
        for event in update.events {
            self.screen.push(format!("{}: {event:?}", self.step));
            self.events.push(event);
        }
        if let Some(snapshot) = update.snapshot {
            self.screen.push(format!("{}: {snapshot:?}", self.step));
        }
    }

    fn command(&mut self, intent: VideoScreenIntent, context: &VideoPortContext) {
        self.port.submit(intent, context);
        self.table.settle().expect("команда принята");
        for _ in 0..STEPS_PER_COMMAND {
            self.advance();
        }
    }
}

/// Вход в видео → запись → пауза → продолжение → стоп → выключение службы, всё за очередью ходов.
fn run_session(seed: u64) -> RunLog {
    let time = ManualTimeSource::starting_at(
        MonotonicNanos::from_nanos(1_000_000),
        BoottimeNanos::from_nanos(2_000_000),
    );
    let table = TurnTable::new(
        time.clone(),
        TurnLimits {
            longest_turn: Duration::from_secs(30),
            most_rounds: 1_000,
        },
    );
    let _dismiss = DismissOnDrop(Arc::clone(&table));

    let platform = Arc::new(FakeShellPlatform::new(64 * 1024 * 1024 * 1024));
    let fake = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let render = Arc::new(SlowRender {
        inner: Arc::clone(&fake),
        jitter: Jitter(AtomicU64::new(seed)),
    });
    let context = VideoPortContext {
        settings: VideoSettings::default(),
        screen_mode: ScreenVideoMode::VideoMode,
        ..VideoPortContext::default()
    };

    let (ready, service_out) = mpsc::channel();
    let (platform_in, render_in, time_in, context_in) = (
        Arc::clone(&platform),
        Arc::clone(&render),
        time.clone(),
        context.clone(),
    );
    // Служба создаётся ПОТОКОМ ЗА СТОЛОМ: только так её рабочий поток получает место в очереди.
    table
        .spawn("assembly", move || {
            let recorder = ProductVideoRecorder::new(
                Arc::new(RecordingPlatformBridge(Arc::clone(&platform_in))),
                Arc::clone(&platform_in) as Arc<dyn shell_contract::haptics::HapticsService>,
                Arc::new(SilentShutterSound::default()),
                Arc::clone(&render_in) as Arc<dyn RenderControl>,
                time_in,
            )
            .with_render_status(Arc::clone(&render_in) as Arc<dyn RenderStatusSource>);
            let driver = VideoRecorderDriver::new(
                recorder,
                render_in as Arc<dyn RenderStatusSource>,
                VideoDeviceLimits::oneplus_cph2447(),
            );
            let service = VideoControlService::spawn(driver, context_in, VideoControlTiming::default())
                .expect("поток службы видеозаписи");
            ready.send(service).expect("тест ждёт службу");
        })
        .expect("поток сборки");
    table.settle().expect("запуск службы");
    let service = service_out.try_recv().expect("служба собрана за один settle");

    let mut driver = Driver {
        table: Arc::clone(&table),
        time,
        port: service.attach_screen(),
        step: 0,
        screen: Vec::new(),
        events: Vec::new(),
    };
    driver.command(VideoScreenIntent::ArmPreview(PreviewArmCause::EnteredVideo), &context);
    driver.command(
        VideoScreenIntent::StartRecording(VideoRecordingKind::Standard),
        &context,
    );
    driver.command(VideoScreenIntent::PauseRecording, &context);
    driver.command(VideoScreenIntent::ResumeRecording, &context);
    driver.command(VideoScreenIntent::StopRecording(VideoStopReason::UserStopped), &context);

    let saved = driver.events.iter().any(|event| {
        matches!(
            event,
            VideoRecorderEvent::RecordingEnded {
                result: camera_screen::RecordingEndResult::Saved { .. },
                ..
            }
        )
    });
    assert!(saved, "запись остановлена и сохранена: {:#?}", driver.screen);

    // Выключение из потока за столом: ожидание конца рабочего потока уступает ему ходы.
    let screen = driver.screen;
    drop(driver.port);
    let outcome = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&outcome);
    table
        .spawn("shutdown", move || {
            *seen.lock().expect("итог") = Some(service.shutdown());
        })
        .expect("поток выключения");
    table.settle().expect("выключение");
    assert_eq!(*outcome.lock().expect("итог"), Some(VideoControlShutdown::Finished));

    RunLog {
        screen,
        render_commands: format!("{:?}", fake.video_commands_since(0)),
        platform_events: platform.events(),
    }
}

#[test]
fn recording_session_repeats_step_by_step_whatever_the_render_speed() {
    let first = run_session(1);
    let second = run_session(987_654_321);
    assert_eq!(first, second);
    assert!(
        first.platform_events.iter().any(|event| event == "encoder:finish"),
        "файл дописан: {:?}",
        first.platform_events
    );
    assert!(
        first.render_commands.contains("AttachEncoder"),
        "{}",
        first.render_commands
    );
    assert!(first.render_commands.contains("Pause"), "{}", first.render_commands);
}
