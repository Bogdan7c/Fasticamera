//! Водитель над поддельным источником и маленьким «приложением»: порядок событий кадра, тики, поручения, пределы.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use camera_contract::ids::CameraId;
use camera_source::stepping::{
    MaterialFrame, MaterialSegment, NothingDue, OrderOutcome, SteppedFeed, TakeControlError, UpcomingFrame,
};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::{SharedTimeSource, TimeSource, fake::ManualTimeSource};
use shell_contract::turns;
use shell_contract::vsync::{VsyncSource, VsyncWait};

use std::time::Instant;

use super::*;
use crate::vsync::{DesktopVsync, RefreshRate, VsyncConfig, VsyncMode};

const MS: i64 = 1_000_000;

fn limits() -> DriverLimits {
    DriverLimits {
        turns: TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 1000,
        },
        longest_starvation: Duration::from_millis(500),
        longest_job: Duration::from_millis(500),
        step_without_ticks: Duration::from_millis(5),
    }
}

/// Что увидело «приложение», с временем сцены в миллисекундах.
type Log = Arc<Mutex<Vec<String>>>;

/// Источник: кадры каждые 20 мс, начиная с 30-й; ведёт список того, что у него просили.
struct FakeFeed {
    time: Arc<ManualTimeSource>,
    log: Log,
    frames: u64,
    next: AtomicU64,
    /// Кадр, которому один раз не хватит места.
    no_room_once: Mutex<Option<u64>>,
    last: Mutex<OrderOutcome>,
}

impl FakeFeed {
    fn write(&self, what: &str) {
        let now = self.time.boottime().expect("часы").as_nanos() / MS;
        self.log.lock().expect("список").push(format!("{now} {what}"));
    }
}

impl SteppedFeed for FakeFeed {
    fn take_control(&self, _segment: MaterialSegment) -> Result<(), TakeControlError> {
        Ok(())
    }

    fn upcoming(&self) -> UpcomingFrame {
        let index = self.next.load(Ordering::SeqCst);
        if index == self.frames {
            return UpcomingFrame::Finished;
        }
        let at = BoottimeNanos::from_nanos((30 + 20 * i64::try_from(index).expect("мало")) * MS);
        UpcomingFrame::Due {
            at,
            frame: MaterialFrame {
                index,
                scene_ns: at.as_nanos(),
            },
            camera: CameraId::new("2").expect("имя камеры"),
        }
    }

    fn advance_clock(&self, to: BoottimeNanos) {
        let now = self.time.boottime().expect("часы").as_nanos();
        self.time
            .advance(Duration::from_nanos(u64::try_from(to.as_nanos() - now).unwrap_or(0)));
    }

    fn deliver_sensors(&self) {
        self.write("датчики");
    }

    fn order_frame(&self) -> Result<(), NothingDue> {
        let index = self.next.load(Ordering::SeqCst);
        if self
            .no_room_once
            .lock()
            .expect("место")
            .take_if(|full| *full == index)
            .is_some()
        {
            self.write("нет места");
            *self.last.lock().expect("итог") = OrderOutcome::NoRoom;
            return Ok(());
        }
        self.write(&format!("кадр {index}"));
        self.next.fetch_add(1, Ordering::SeqCst);
        *self.last.lock().expect("итог") = OrderOutcome::Delivered {
            frame: MaterialFrame { index, scene_ns: 0 },
            camera: CameraId::new("2").expect("имя камеры"),
            timestamp: BoottimeNanos::from_nanos(0),
            frame_number: None,
        };
        Ok(())
    }

    fn last_order(&self) -> OrderOutcome {
        self.last.lock().expect("итог").clone()
    }

    fn hold_before_material(&self) {}

    fn begin_material(&self) {}

    fn scene_time_of(&self, _sensor_ns: i64) -> Option<i64> {
        None
    }
}

struct Rig {
    driver: StepDriver,
    feed: Arc<FakeFeed>,
    log: Log,
    vsync: DesktopVsync,
}

fn rig(frames: u64) -> Rig {
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0));
    let log = Log::default();
    let feed = Arc::new(FakeFeed {
        time: Arc::clone(&time),
        log: Arc::clone(&log),
        frames,
        next: AtomicU64::new(0),
        no_room_once: Mutex::default(),
        last: Mutex::default(),
    });
    let shared: SharedTimeSource = time;
    let vsync = DesktopVsync::new(
        VsyncConfig {
            refresh_rate: RefreshRate::from_millihertz(40_000).expect("40 Гц"),
            mode: VsyncMode::SteppedByDriver,
        },
        Arc::clone(&shared),
    );
    Rig {
        driver: StepDriver::new(feed.clone(), shared, limits(), StepPace::Unlimited),
        feed,
        log,
        vsync,
    }
}

impl Rig {
    /// «Рендер»: пишет каждый полученный тик.
    fn start_screen(&mut self) {
        let subscription = self.vsync.start_vsync().expect("такт");
        let feed = Arc::clone(&self.feed);
        self.driver
            .run_job("screen-start", move || {
                turns::spawn(thread::Builder::new(), move || {
                    let mut seen = 0;
                    while let VsyncWait::Tick { tick, .. } = subscription.wait_next(seen, Duration::from_secs(3600)) {
                        seen = tick.sequence;
                        feed.write(&format!("экран {}", tick.frame_time.as_nanos() / MS));
                    }
                })
                .expect("поток")
            })
            .expect("поручение");
        self.driver.attach_ticks(self.vsync.step_ticks()).expect("такт");
    }

    fn lines(&self) -> Vec<String> {
        self.log.lock().expect("список").clone()
    }
}

/// Человек, который действует перед каждым кадром.
struct WritesActions(Arc<FakeFeed>);

impl HumanInput for WritesActions {
    fn act_before(&self, upcoming: MaterialFrame) -> usize {
        self.0.write(&format!("человек перед {}", upcoming.index));
        1
    }
}

#[test]
fn every_frame_step_follows_the_one_named_order_and_ticks_stay_on_their_grid() {
    let mut rig = rig(3);
    rig.start_screen();
    rig.driver.let_act(Arc::new(WritesActions(Arc::clone(&rig.feed))));
    while rig.driver.step().expect("шаг") != StepOutcome::Finished {}
    assert_eq!(
        rig.lines(),
        [
            "25 экран 25",
            "30 человек перед 0",
            "30 датчики",
            "30 кадр 0",
            // Тик и кадр в один миг: сначала кадр, чтобы экран показал уже его.
            "50 человек перед 1",
            "50 датчики",
            "50 кадр 1",
            "50 экран 50",
            "70 человек перед 2",
            "70 датчики",
            "70 кадр 2",
        ]
    );
    let totals = rig.driver.totals();
    assert_eq!((totals.frames, totals.ticks, totals.human_actions), (3, 2, 3));
}

#[test]
fn a_frame_without_room_waits_for_a_tick_and_is_not_lost() {
    let mut rig = rig(1);
    *rig.feed.no_room_once.lock().expect("место") = Some(0);
    rig.start_screen();
    let outcomes: Vec<StepOutcome> = (0..4).map(|_| rig.driver.step().expect("шаг")).collect();
    assert!(matches!(
        outcomes[..],
        [
            StepOutcome::Tick,
            StepOutcome::NoRoom,
            StepOutcome::Tick,
            StepOutcome::Frame(MaterialFrame { index: 0, .. })
        ]
    ));
}

/// Человек, который перед кадром 0 «переключает камеру»: следующим становится кадр 1.
struct SwitchesCamera(Arc<FakeFeed>);

impl HumanInput for SwitchesCamera {
    fn act_before(&self, upcoming: MaterialFrame) -> usize {
        if upcoming.index != 0 {
            return 0;
        }
        self.0.next.store(1, Ordering::SeqCst);
        1
    }
}

#[test]
fn an_action_that_changes_the_next_frame_is_respected() {
    let mut rig = rig(2);
    rig.start_screen();
    rig.driver.let_act(Arc::new(SwitchesCamera(Arc::clone(&rig.feed))));
    let outcomes: Vec<StepOutcome> = (0..3).map(|_| rig.driver.step().expect("шаг")).collect();
    assert_eq!(outcomes[1], StepOutcome::Reconsidered);
    assert!(matches!(
        outcomes[2],
        StepOutcome::Frame(MaterialFrame { index: 1, .. })
    ));
    assert!(
        !rig.lines().iter().any(|line| line.contains("кадр 0")),
        "{:?}",
        rig.lines()
    );
    assert_eq!(rig.driver.totals().human_actions, 1);
}

#[test]
fn a_job_may_wait_for_scene_time_and_gets_it() {
    let mut rig = rig(0);
    rig.start_screen();
    let (_keep, never) = mpsc::channel::<()>();
    let waited = rig
        .driver
        .run_job("waits", move || turns::recv_timeout(&never, Duration::from_millis(60)))
        .expect("поручение");
    assert_eq!(waited, Err(mpsc::RecvTimeoutError::Timeout));
    // Срок 60 мс наступает не раньше третьего тика по сетке 25 мс.
    assert_eq!(rig.driver.totals().ticks, 3);
}

#[test]
fn an_endless_job_and_a_fallen_one_are_named() {
    let mut rig = rig(0);
    rig.start_screen();
    let (_keep, never) = mpsc::channel::<()>();
    let error = rig
        .driver
        .run_job("endless", move || turns::recv(&never))
        .expect_err("предел");
    assert!(
        matches!(error, DriverError::JobTooLong { job: "endless", .. }),
        "{error}"
    );
    let error = rig.driver.run_job("falls", || panic!("намеренно")).expect_err("паника");
    assert!(matches!(error, DriverError::JobPanicked("falls")), "{error}");
}

#[test]
fn pace_slows_the_run_down_and_changes_nothing_in_it() {
    let run = |pace| {
        let mut rig = rig(3);
        rig.start_screen();
        rig.driver.set_pace(pace);
        let started = Instant::now();
        while rig.driver.step().expect("шаг") != StepOutcome::Finished {}
        (rig.lines(), started.elapsed())
    };
    let (fast, _) = run(StepPace::Unlimited);
    let (paced, took) = run(StepPace::Paced(0.5));
    assert_eq!(paced, fast);
    // От первого события (25 мс) до последнего (70 мс) сцены — 90 мс вдвое медленнее жизни.
    assert!(took >= Duration::from_millis(90), "{took:?}");
}
