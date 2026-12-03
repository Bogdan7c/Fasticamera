//! Пауза слежения автоэкспозиции на время CALIBRATE через настоящий источник кадров экрана (08d).

use camera_screen::modes::CaptureMode;
use camera_screen::{ExposureTrackingHold, ScreenAction};

use super::*;
use crate::camera_screen_input::ScreenInputSender;

struct HoldPort {
    outcome: Arc<Mutex<CameraIntentOutcome>>,
    holds: Arc<Mutex<Vec<ExposureTrackingHold>>>,
}

impl CameraIntentPort for HoldPort {
    fn deliver(&self, intent: ScreenCameraIntent) -> CameraIntentOutcome {
        if let ScreenCameraIntent::HoldExposureTracking(hold) = intent {
            self.holds.lock().expect("замок").push(hold);
            return *self.outcome.lock().expect("замок");
        }
        CameraIntentOutcome::Sent(CommandId(0))
    }
}

struct Stand {
    source: CameraScreenSource,
    sender: ScreenInputSender,
    board: Arc<ScreenBoard>,
    outcome: Arc<Mutex<CameraIntentOutcome>>,
    holds: Arc<Mutex<Vec<ExposureTrackingHold>>>,
    now_ms: i64,
}

impl Stand {
    fn start() -> Self {
        let outcome = Arc::new(Mutex::new(CameraIntentOutcome::Sent(CommandId(1))));
        let holds = Arc::new(Mutex::new(Vec::new()));
        let (sender, receiver) = screen_input_channel(16);
        let board = Arc::new(ScreenBoard::default());
        let source = CameraScreenSource::new(ScreenSourceParts {
            look_white_stops: crate::look_white_stops::LookWhiteStopsWatcher::silent(),
            scope_labels: crate::scope_labels::ScopeLabelsWatcher::silent(),
            screen: CameraScreen::new(
                ScreenConfig::default(),
                ui_kit::tokens::UiKitTokens::default(),
                ui_core::time::MotionPreference::Full,
            )
            .expect("экран"),
            input: receiver,
            facts: Box::new(LiveFacts),
            look_facts: None,
            gravity: GravityLink::Unavailable {
                reason: "тест".to_owned(),
            },
            executor: EffectExecutor::new(EffectTargets {
                camera: Box::new(HoldPort {
                    outcome: Arc::clone(&outcome),
                    holds: Arc::clone(&holds),
                }),
                haptics: Arc::new(QuietHaptics),
                commands: Arc::new(QuietCommands),
                render: RecordingRenderControl::new(),
                capture: Arc::new(NoCapture),
                shutter_sound: Arc::new(crate::camera_screen_service::SilentShutterSound::default()),
                lens: camera_contract::zoom::LensIntentChannel::new(),
                look: None,
            }),
            board: Arc::clone(&board),
            report_min_interval: Duration::ZERO,
        });
        Self {
            source,
            sender,
            board,
            outcome,
            holds,
            now_ms: 0,
        }
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.now_ms += 16;
            self.source.produce_frame(&frame_request(self.now_ms)).expect("кадр");
        }
    }

    fn act(&mut self, action: ScreenAction) {
        self.sender.send_action(action);
        self.frames(1);
    }

    fn answer(&self, outcome: CameraIntentOutcome) {
        *self.outcome.lock().expect("замок") = outcome;
    }

    fn attempts(&self) -> Vec<ExposureTrackingHold> {
        self.holds.lock().expect("замок").clone()
    }

    fn counters(&self) -> crate::camera_exposure_hold::ExposureHoldCounters {
        self.board.latest().expect("отчёт").effects.exposure_hold
    }
}

const RUNNING: ExposureTrackingHold = ExposureTrackingHold::Running;
const PAUSED: ExposureTrackingHold = ExposureTrackingHold::PausedForCalibration;

#[test]
fn photo_to_calibrate_to_photo_drives_exposure_hold_and_retries_queue_full() {
    let mut stand = Stand::start();
    stand.frames(4);
    assert_eq!(stand.attempts(), vec![RUNNING]);

    stand.act(ScreenAction::ModeSelected(CaptureMode::Calibrate));
    stand.frames(4);
    assert_eq!(stand.attempts(), vec![RUNNING, PAUSED]);

    // QueueFull on returning to PHOTO keeps retrying until accepted.
    stand.answer(CameraIntentOutcome::QueueFull);
    stand.act(ScreenAction::ModeSelected(CaptureMode::Photo));
    stand.frames(2);
    assert_eq!(stand.attempts(), vec![RUNNING, PAUSED, RUNNING, RUNNING, RUNNING]);
    assert_eq!(stand.counters().queue_full, 3);

    stand.answer(CameraIntentOutcome::Sent(CommandId(2)));
    stand.frames(4);
    assert_eq!(
        stand.attempts(),
        vec![RUNNING, PAUSED, RUNNING, RUNNING, RUNNING, RUNNING]
    );
    assert_eq!(stand.counters().accepted, 3);
}
