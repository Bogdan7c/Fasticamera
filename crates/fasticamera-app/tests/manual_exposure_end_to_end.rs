//! Сквозные тесты ручной выдержки и ISO (сессия 08e):
//! палец → `CameraScreen` → `EffectExecutor` → `HandleCameraPort` → `CameraEngine` (fake HAL)
//! → `CameraStatus` → `EngineFactsSource` → `CameraScreen`.
//!
//! Без GPU-окна (никогда не пропускаются на headless CI), на настоящей связке движка и экрана.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в сквозных тестах падение и есть сигнал о провале"
)]

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camera_android::BackendDiagnostics;
use camera_contract::capabilities::{ExposureTimeRange, IsoRange, ManualSensorRanges};
use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso, ManualExposureAdjustment};
use camera_contract::fixtures::oneplus11_visible_cameras;
use camera_contract::ids::LensRole;
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_contract::three_a::{AeAfLock, PointOfInterest};
use camera_contract::zoom::LensIntentChannel;
use camera_core::CameraHandle;
use camera_core::fake::FakeBackendControl;
use camera_core::status::CameraStatus;
use camera_screen::modes::CaptureMode;
use camera_screen::shutter::ShotRequest;
use camera_screen::{CameraScreen, ScreenAction, ScreenConfig, ScreenTouch};
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_screen_capture::{CaptureService, SubmitOutcome};
use fasticamera::camera_screen_effects::{
    CameraIntentOutcome, CameraIntentPort, EffectExecutor, EffectTargets, HandleCameraPort,
};
use fasticamera::camera_screen_facts::EngineFactsSource;
use fasticamera::camera_screen_input::{InputDelivery, ScreenInputSender, screen_input_channel};
use fasticamera::camera_screen_service::SilentShutterSound;
use fasticamera::camera_screen_source::{
    CameraScreenSource, GravityLink, PanelKind, ScreenBoard, ScreenReport, ScreenSourceParts, ShutterPlacement,
};
use fasticamera::camera_service::CameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, start_camera};
use fasticamera::look_white_stops::LookWhiteStopsWatcher;
use fasticamera::raw_stream_services::RawStreamServices;
use fasticamera::scope_labels::ScopeLabelsWatcher;
use fasticamera::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use look_contract::LookRecipe;
use render_loop::ui_overlay::UiOverlayCommand;
use shell_contract::clock::MonotonicNanos;
use shell_contract::commands::{CommandOutcome, FrameRate, FrameRateOutcome, ScreenWake, ShellCommands};
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticRealizationKind, HapticsService};
use shell_contract::surface::SurfaceSize;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};
use ui_core::geometry::Point;
use ui_draw::frame_source::{BackdropContinuity, UiFrameRequest, UiFrameSource};
use ui_draw::geometry::PxSize;
use ui_kit::tokens::UiKitTokens;

const SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};
const SURFACE_WIDTH_PT: f32 = 440.0;
const UI_FRAME_MS: i64 = 16;
const WAIT: Duration = Duration::from_secs(10);
const FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);

struct QuietHaptics;
impl HapticsService for QuietHaptics {
    fn play(&self, _pattern: HapticPattern) -> HapticOutcome {
        HapticOutcome::Queued(HapticRealizationKind::Primitive)
    }
}

struct QuietCommands;
impl ShellCommands for QuietCommands {
    fn request_camera_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn set_preferred_frame_rate(&self, _rate: FrameRate) -> FrameRateOutcome {
        FrameRateOutcome::Applied
    }
    fn open_system_gallery(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn keep_screen_on(&self, _wake: ScreenWake) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

struct NoCapture;
impl CaptureService for NoCapture {
    fn submit(&self, _request: ShotRequest, _look: LookRecipe, _now: MonotonicNanos) -> SubmitOutcome {
        SubmitOutcome::Accepted
    }
}

struct QuietRender;
impl RenderControl for QuietRender {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn ui_overlay(&self, _command: UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
}

struct ManualStand {
    _services: CameraServices,
    handle: CameraHandle,
    control: Arc<FakeBackendControl>,
    source: CameraScreenSource,
    sender: ScreenInputSender,
    board: Arc<ScreenBoard>,
    ui_frame_index: i64,
}

impl ManualStand {
    fn start() -> Self {
        let mut cameras = oneplus11_visible_cameras();
        // Сужаем диапазоны фронтальной камеры (cam1), чтобы смена камеры честно зажимала и ISO, и выдержку.
        if let Some(front) = cameras
            .iter_mut()
            .find(|c| c.id == camera_contract::fixtures::camera_id("1"))
        {
            front.capabilities.manual_sensor = ManualSensorRanges::Supported {
                iso: IsoRange { min: 100, max: 1600 },
                exposure_time: ExposureTimeRange {
                    shortest: Duration::from_micros(100),
                    longest: Duration::from_millis(500),
                },
                max_frame_duration: camera_contract::capabilities::FrameDuration::from_nanos(500_000_000),
            };
        }
        let control = FakeBackendControl::new();
        control.set_cameras(cameras);
        let services = start_camera(
            &CameraConfig::default(),
            CameraBackendParts {
                factory: control.factory(),
                diagnostics: Arc::new(BackendDiagnostics::new(4)),
                raw_stream: RawStreamServices::detached(),
            },
        );
        let handle = services.running().expect("движок запущен").handle().clone();
        let (sender, receiver) = screen_input_channel(64);
        let board = Arc::new(ScreenBoard::default());
        let executor = EffectExecutor::new(EffectTargets {
            camera: Box::new(HandleCameraPort::new(handle.clone())),
            haptics: Arc::new(QuietHaptics),
            commands: Arc::new(QuietCommands),
            render: Arc::new(QuietRender),
            capture: Arc::new(NoCapture),
            shutter_sound: Arc::new(SilentShutterSound::default()),
            lens: LensIntentChannel::new(),
            look: None,
        });
        let screen = CameraScreen::new(
            ScreenConfig::default(),
            UiKitTokens::default(),
            ui_core::time::MotionPreference::Full,
        )
        .expect("экран");
        let source = CameraScreenSource::new(ScreenSourceParts {
            look_white_stops: LookWhiteStopsWatcher::silent(),
            scope_labels: ScopeLabelsWatcher::silent(),
            screen,
            input: receiver,
            facts: Box::new(EngineFactsSource::new(handle.clone())),
            look_facts: None,
            gravity: GravityLink::Unavailable {
                reason: "e2e тест".to_owned(),
            },
            executor,
            board: Arc::clone(&board),
            report_min_interval: Duration::ZERO,
        });
        sender.send_action(ScreenAction::SurfaceResized(SURFACE));
        handle.enter_foreground().expect("вход на передний план");
        handle
            .wait_until_status(WAIT, |status| status.state.name() == "streaming")
            .expect("поток пошёл");

        let mut stand = Self {
            _services: services,
            handle,
            control,
            source,
            sender,
            board,
            ui_frame_index: 0,
        };
        stand.complete_camera_frames(2);
        stand.ui_frames(3);
        stand
    }

    fn complete_camera_frames(&self, count: u64) {
        for _ in 0..count {
            let before = self.handle.status().stream.results_completed;
            self.control.complete_frames(1, FRAME_INTERVAL);
            self.handle
                .wait_until_status(WAIT, |status| status.stream.results_completed > before)
                .expect("движок получил результат кадра");
        }
    }

    fn status(&self) -> CameraStatus {
        self.handle.status()
    }

    fn wait_status(&self, what: &str, pred: impl Fn(&CameraStatus) -> bool) -> CameraStatus {
        self.handle
            .wait_until_status(WAIT, pred)
            .unwrap_or_else(|| panic!("не дождались {what}; статус {:?}", self.status().three_a.controls))
    }

    fn report(&self) -> ScreenReport {
        self.board.latest().expect("отчёт экрана опубликован")
    }

    fn ui_frames(&mut self, count: usize) {
        for _ in 0..count {
            self.ui_frame_index += 1;
            let request = UiFrameRequest {
                present_time: MonotonicNanos::from_nanos(self.ui_frame_index * UI_FRAME_MS * 1_000_000),
                logical_size: PxSize::new(SURFACE.width_px as f32, SURFACE.height_px as f32),
                px_per_pt: SURFACE.width_px as f32 / SURFACE_WIDTH_PT,
                backdrop: BackdropContinuity::Live,
            };
            self.source.produce_frame(&request).expect("кадр экрана");
        }
    }

    fn touch(&mut self, phase: TouchPhase, point_pt: Point) {
        let px_per_pt = f64::from(SURFACE.width_px) / f64::from(SURFACE_WIDTH_PT);
        let time = MonotonicNanos::from_nanos((self.ui_frame_index + 1) * UI_FRAME_MS * 1_000_000);
        assert_eq!(
            self.sender.send_touch(ScreenTouch::Sample(TouchSample {
                pointer: PointerId::new(0),
                phase,
                position: SurfacePoint {
                    x_px: (point_pt.x * px_per_pt) as f32,
                    y_px: (point_pt.y * px_per_pt) as f32,
                },
                time,
            })),
            InputDelivery::Queued
        );
    }

    fn tap(&mut self, point: Point) {
        self.touch(TouchPhase::Began, point);
        self.ui_frames(3);
        self.touch(TouchPhase::Ended, point);
        self.ui_frames(2);
    }

    fn long_press(&mut self, point: Point, hold_ms: i64) {
        let frames = usize::try_from((hold_ms + UI_FRAME_MS - 1) / UI_FRAME_MS).expect("неотрицательно");
        self.touch(TouchPhase::Began, point);
        self.ui_frames(frames);
        self.touch(TouchPhase::Ended, point);
        self.ui_frames(2);
    }

    fn drag(&mut self, from: Point, to: Point, duration_ms: i64) {
        self.touch(TouchPhase::Began, from);
        let steps = (duration_ms / UI_FRAME_MS).max(1);
        for step in 1..=steps {
            let t = step as f64 / steps as f64;
            self.touch(
                TouchPhase::Moved,
                Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t),
            );
            self.ui_frames(1);
        }
        // Пауза в конце перетаскивания обнуляет скорость отпускания, чтобы линейка сразу встала в покой.
        self.touch(TouchPhase::Moved, to);
        self.ui_frames(4);
        self.touch(TouchPhase::Ended, to);
        self.ui_frames(10);
    }

    fn act(&mut self, action: ScreenAction) {
        assert_eq!(self.sender.send_action(action), InputDelivery::Queued);
    }
}

#[test]
fn photo_drop_card_drives_shutter_iso_and_auto_through_real_engine() {
    let mut stand = ManualStand::start();
    assert_eq!(stand.status().three_a.controls.shutter, Control::Auto);
    assert_eq!(stand.status().three_a.controls.iso, Control::Auto);

    let drop = stand
        .source
        .manual_exposure_touch_targets()
        .expect("цели выдержки")
        .button
        .center();
    stand.tap(drop);
    stand.ui_frames(45);
    assert_eq!(stand.report().state.panel, PanelKind::Submenu);
    assert_eq!(
        stand.report().state.shutter_placement,
        ShutterPlacement::RaisedAboveCard
    );

    let card = stand
        .source
        .manual_exposure_touch_targets()
        .expect("цели")
        .card
        .expect("карточка открыта");

    // 1. Тянем выдержку: AUTO -> S (выдержка ручная, ISO на автомате). Дожидаемся успокоения шкалы.
    let s_center = card.shutter_ruler.center();
    stand.drag(s_center, Point::new(s_center.x + 80.0, s_center.y), 120);
    stand.ui_frames(40);
    let after_shutter = stand.wait_status("выдержка стала ручной", |s| {
        !s.three_a.controls.shutter.is_auto()
    });
    assert!(after_shutter.three_a.controls.iso.is_auto());
    let chosen_shutter = match after_shutter.three_a.controls.shutter {
        Control::Manual(v) => v,
        Control::Auto => unreachable!(),
    };
    assert!(
        chosen_shutter.duration() <= Duration::from_secs(1),
        "потолок превью 1 s"
    );

    // 2. Тянем ISO: S -> M (обе оси ручные).
    let i_center = card.iso_ruler.center();
    stand.drag(i_center, Point::new(i_center.x - 80.0, i_center.y), 120);
    stand.ui_frames(40);
    let after_iso = stand.wait_status("ISO стал ручным (режим M)", |s| {
        !s.three_a.controls.shutter.is_auto() && !s.three_a.controls.iso.is_auto()
    });
    assert_eq!(after_iso.three_a.controls.shutter, Control::Manual(chosen_shutter));

    // 3. Auto на выдержке -> остаётся только ручной ISO.
    stand.tap(card.shutter_auto);
    let after_sa = stand.wait_status("выдержка вернулась в Auto", |s| {
        s.three_a.controls.shutter.is_auto() && !s.three_a.controls.iso.is_auto()
    });
    assert!(after_sa.three_a.controls.shutter.is_auto());

    // 4. Auto на ISO -> полный AUTO.
    stand.tap(card.iso_auto);
    stand.wait_status("полный AUTO", |s| {
        s.three_a.controls.shutter.is_auto() && s.three_a.controls.iso.is_auto()
    });
}

#[test]
fn camera_switch_clamps_manual_values_and_preserves_auto_axis() {
    let stand = ManualStand::start();
    // Фронтальная камера OnePlus 11 поддерживает 30 к/с, поэтому переводим поток на 30 к/с.
    stand
        .handle
        .configure(StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::FourByThree,
            frame_rate: TargetFrameRate::new(30).expect("30 к/с"),
        })
        .expect("configure 30fps");
    stand.wait_status("поток на 30 к/с", |s| {
        matches!(
            &s.state,
            camera_core::CameraState::Streaming { stream } if stream.stream.frame_rate.frames_per_second() == 30
        )
    });
    // На основной камере (cam2) задаём ISO 3200 и 1s вручную.
    let one_sec = ExposureTime::from_nonzero_nanos(NonZeroU64::new(1_000_000_000).expect("1s"));
    let iso_3200 = Iso::new(3200).expect("3200");
    stand
        .handle
        .adjust_exposure(ManualExposureAdjustment::Shutter {
            value: Control::Manual(one_sec),
        })
        .expect("shutter");
    stand
        .handle
        .adjust_exposure(ManualExposureAdjustment::Iso {
            value: Control::Manual(iso_3200),
        })
        .expect("iso");
    stand.wait_status("cam2 M 1s/3200", |s| {
        s.three_a.controls.shutter == Control::Manual(one_sec) && s.three_a.controls.iso == Control::Manual(iso_3200)
    });

    // Переключаемся на фронтальную cam1 (максимум ISO = 1600, выдержка ≤ 500ms):
    // сначала ждём переключения активного потока движка на cam1, затем завершаем кадр новой сессии
    // и проверяем честный зажим обеих осей.
    stand.handle.switch_to(LensRole::Front).expect("switch front");
    stand.wait_status("поток движка переключён на cam1", |s| {
        matches!(&s.state, camera_core::CameraState::Streaming { stream } if stream.stream.camera == camera_contract::fixtures::camera_id("1"))
    });
    stand.complete_camera_frames(1);
    let front_status = stand.wait_status(
        "переключение на фронт с зажимом ISO 1600 и 500ms",
        |s| {
            s.lens
                .active
                .as_ref()
                .is_some_and(|active| active.camera == camera_contract::fixtures::camera_id("1"))
                && s.three_a.controls.iso == Control::Manual(Iso::new(1600).expect("1600"))
        },
    );
    let front_shutter = match front_status.three_a.controls.shutter {
        Control::Manual(v) => v,
        Control::Auto => panic!("выдержка должна остаться ручной после переключения камеры"),
    };
    assert_eq!(front_shutter.duration(), Duration::from_millis(500));

    // Обратно на cam2 ставим режим приоритета ISO (выдержка = Auto, ISO = 3200), и снова переключаемся на cam1:
    // ось Auto обязана остаться Auto, ISO зажимается до 1600.
    stand.handle.switch_to(LensRole::Wide).expect("switch back");
    stand.wait_status("поток движка переключён на cam2", |s| {
        matches!(&s.state, camera_core::CameraState::Streaming { stream } if stream.stream.camera == camera_contract::fixtures::camera_id("2"))
    });
    stand.complete_camera_frames(1);
    stand.wait_status("вернулись на cam2", |s| {
        s.lens
            .active
            .as_ref()
            .is_some_and(|active| active.camera == camera_contract::fixtures::camera_id("2"))
    });
    stand
        .handle
        .adjust_exposure(ManualExposureAdjustment::Shutter { value: Control::Auto })
        .expect("auto shutter");
    stand
        .handle
        .adjust_exposure(ManualExposureAdjustment::Iso {
            value: Control::Manual(iso_3200),
        })
        .expect("iso 3200");
    stand.wait_status("cam2 ISO-priority", |s| {
        s.three_a.controls.shutter.is_auto() && s.three_a.controls.iso == Control::Manual(iso_3200)
    });

    stand.handle.switch_to(LensRole::Front).expect("switch front again");
    stand.wait_status("поток движка снова переключён на cam1", |s| {
        matches!(&s.state, camera_core::CameraState::Streaming { stream } if stream.stream.camera == camera_contract::fixtures::camera_id("1"))
    });
    stand.complete_camera_frames(1);
    let front_iso_prio = stand.wait_status("фронт с сохранённым Auto выдержки", |s| {
        s.lens
            .active
            .as_ref()
            .is_some_and(|active| active.camera == camera_contract::fixtures::camera_id("1"))
            && s.three_a.controls.iso == Control::Manual(Iso::new(1600).expect("1600"))
    });
    assert_eq!(
        front_iso_prio.three_a.controls.shutter,
        Control::Auto,
        "ось выдержки на Auto обязана остаться на Auto при смене камеры"
    );
}

#[test]
fn m_mode_keeps_af_tap_and_lock_working_and_blocks_ev_drag() {
    let mut stand = ManualStand::start();
    let shutter_20ms = ExposureTime::from_nonzero_nanos(NonZeroU64::new(20_000_000).expect("20ms"));
    let iso_800 = Iso::new(800).expect("800");
    stand
        .handle
        .adjust_exposure(ManualExposureAdjustment::Shutter {
            value: Control::Manual(shutter_20ms),
        })
        .expect("shutter");
    stand
        .handle
        .adjust_exposure(ManualExposureAdjustment::Iso {
            value: Control::Manual(iso_800),
        })
        .expect("iso");
    stand.wait_status("режим M", |s| {
        s.three_a.controls.shutter == Control::Manual(shutter_20ms)
            && s.three_a.controls.iso == Control::Manual(iso_800)
    });
    stand.complete_camera_frames(2);
    stand.ui_frames(3);

    // Попытка подвинуть EV-компенсацию в режиме M отклоняется экраном и не доходит до движка.
    stand.act(ScreenAction::ExposureDragged {
        requested: ExposureBias::from_ev(1.0).expect("1 EV"),
        at: MonotonicNanos::from_nanos(100_000_000),
    });
    stand.ui_frames(2);
    assert_eq!(stand.status().three_a.controls.exposure_bias.ev(), 0.0);

    // Тап по кадру двигает только AF, не сбрасывая ручную выдержку и ISO.
    stand.tap(Point::new(220.0, 400.0));
    let after_tap = stand.wait_status("AF по тапу в режиме M", |s| {
        matches!(s.three_a.point, PointOfInterest::Point { .. })
    });
    assert_eq!(after_tap.three_a.controls.shutter, Control::Manual(shutter_20ms));
    assert_eq!(after_tap.three_a.controls.iso, Control::Manual(iso_800));

    // Долгое нажатие блокирует AE/AF Lock, также не трогая ручную выдержку и ISO.
    stand.long_press(Point::new(220.0, 400.0), 650);
    let after_lock = stand.wait_status("AE/AF Lock в режиме M", |s| s.three_a.lock == AeAfLock::Locked);
    assert_eq!(after_lock.three_a.controls.shutter, Control::Manual(shutter_20ms));
    assert_eq!(after_lock.three_a.controls.iso, Control::Manual(iso_800));
}

#[test]
fn calibrate_exposure_capsule_edits_while_paused_and_keeps_edit_on_return() {
    let mut stand = ManualStand::start();

    // Переходим в CALIBRATE -> исполнитель доставляет паузу автоэкспозиции.
    stand.act(ScreenAction::ModeSelected(CaptureMode::Calibrate));
    stand.ui_frames(30);
    let paused_sent = stand.report().effects.exposure_hold.accepted;
    assert!(paused_sent >= 1, "в CALIBRATE пауза AE отправлена движку");

    // Если уйти обратно в PHOTO без правки, остаёмся в AUTO.
    stand.act(ScreenAction::ModeSelected(CaptureMode::Photo));
    stand.ui_frames(30);
    let back_untouched = stand.wait_status("возврат без правки держит AUTO", |s| {
        s.three_a.controls.shutter.is_auto() && s.three_a.controls.iso.is_auto()
    });
    assert!(back_untouched.three_a.controls.shutter.is_auto());

    // Возвращаемся в CALIBRATE и правим выдержку через капсулу и карточку раздела.
    stand.act(ScreenAction::ModeSelected(CaptureMode::Calibrate));
    stand.ui_frames(30);
    let cal_targets = stand.source.calibration_touch_targets().expect("цели CALIBRATE");
    let capsule = cal_targets.exposure_capsule.expect("капсула выдержки");
    stand.tap(capsule);
    stand.ui_frames(40);
    let ruler_center = stand
        .source
        .calibration_touch_targets()
        .expect("цели открытой карточки")
        .manual_shutter_ruler
        .expect("шкала выдержки в разделе");
    stand.drag(ruler_center, Point::new(ruler_center.x + 70.0, ruler_center.y), 120);
    stand.ui_frames(40);
    let edited = stand.wait_status("ручная выдержка задана в CALIBRATE", |s| {
        !s.three_a.controls.shutter.is_auto()
    });
    let saved_shutter = edited.three_a.controls.shutter;

    // При возврате в PHOTO явно заданная в CALIBRATE выдержка сохраняется!
    stand.act(ScreenAction::ModeSelected(CaptureMode::Photo));
    stand.ui_frames(30);
    let after_return = stand.status();
    assert_eq!(after_return.three_a.controls.shutter, saved_shutter);
    assert!(
        stand.report().effects.exposure_hold.accepted > paused_sent,
        "при возврате в PHOTO слежение AE возобновляется"
    );
}

#[test]
fn queue_full_resend_delivers_latest_coalesced_manual_exposure() {
    struct TogglePort {
        block: Arc<Mutex<bool>>,
        sent: Arc<Mutex<Vec<ManualExposureAdjustment>>>,
    }
    impl CameraIntentPort for TogglePort {
        fn deliver(&self, intent: camera_screen::ScreenCameraIntent) -> CameraIntentOutcome {
            if *self.block.lock().expect("lock") {
                return CameraIntentOutcome::QueueFull;
            }
            if let camera_screen::ScreenCameraIntent::AdjustExposure(adj) = intent {
                self.sent.lock().expect("lock").push(adj);
            }
            CameraIntentOutcome::Sent(camera_core::CommandId(1))
        }
    }

    let block = Arc::new(Mutex::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut executor = EffectExecutor::new(EffectTargets {
        camera: Box::new(TogglePort {
            block: Arc::clone(&block),
            sent: Arc::clone(&sent),
        }),
        haptics: Arc::new(QuietHaptics),
        commands: Arc::new(QuietCommands),
        render: Arc::new(QuietRender),
        capture: Arc::new(NoCapture),
        shutter_sound: Arc::new(SilentShutterSound::default()),
        lens: LensIntentChannel::new(),
        look: None,
    });
    let s1 = ExposureTime::from_nonzero_nanos(NonZeroU64::new(10_000_000).expect("10ms"));
    let s2 = ExposureTime::from_nonzero_nanos(NonZeroU64::new(20_000_000).expect("20ms"));
    let i1 = Iso::new(800).expect("800");

    let feedback = executor.execute(vec![
        camera_screen::Effect::Camera(camera_screen::ScreenCameraIntent::AdjustExposure(
            ManualExposureAdjustment::Shutter {
                value: Control::Manual(s1),
            },
        )),
        camera_screen::Effect::Camera(camera_screen::ScreenCameraIntent::AdjustExposure(
            ManualExposureAdjustment::Shutter {
                value: Control::Manual(s2),
            },
        )),
        camera_screen::Effect::Camera(camera_screen::ScreenCameraIntent::AdjustExposure(
            ManualExposureAdjustment::Iso {
                value: Control::Manual(i1),
            },
        )),
    ]);
    assert!(feedback.is_empty());
    assert!(sent.lock().expect("lock").is_empty());
    assert!(!executor.pending_manual_exposure().is_empty());

    *block.lock().expect("lock") = false;
    executor.resend_pending_manual_exposure();
    assert!(executor.pending_manual_exposure().is_empty());
    assert_eq!(
        *sent.lock().expect("lock"),
        vec![
            ManualExposureAdjustment::Shutter {
                value: Control::Manual(s2),
            },
            ManualExposureAdjustment::Iso {
                value: Control::Manual(i1),
            },
        ]
    );
}
