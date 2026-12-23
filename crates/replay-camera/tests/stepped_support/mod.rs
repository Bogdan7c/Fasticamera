//! Пошаговый водитель для тестов: настоящая очередь ходов, «приложение» отдельным участником и порядок шага из E69.
//!
//! Водитель здесь — поток теста. Всё, что делает приложение (настройка камеры, приём кадров, отсчёты гироскопа), идёт
//! заданиями на поток-участник: только так поток подачи садится за тот же стол.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    dead_code,
    reason = "общий стенд тестов пошаговой подачи"
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use camera_source::{CameraSource, MaterialFrame, MaterialSegment, OrderOutcome, SteppedFeed, UpcomingFrame};
use raw_frame_stream::ViewfinderFrames;
use replay_camera::device::VirtualDevicePlan;
use replay_camera::open_scene_source;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{GyroRequest, GyroSubscription, SensorRate};
use shell_contract::time_source::SharedTimeSource;
use shell_contract::turns;
use shell_contract::turns::table::{DismissOnDrop, SeatedThread, TurnLimits, TurnTable};

use super::playback_support::{Rig, Scene, config, read_journal, take};

/// Кадр, как его получило приложение. Всё, что обязано совпасть у двух прогонов.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub camera: String,
    pub timestamp_ns: i64,
    pub bytes: Vec<u8>,
    /// Ответ камеры: разобранный и полный.
    pub details: String,
    pub full_result: Option<Vec<u8>>,
    pub loss: String,
}

/// Отсчёт гироскопа: метка и числа побитово.
pub type Gyro = (i64, [u32; 3]);

/// Что приложение увидело за один заказ.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Что водитель заказывал.
    pub ordered: (MaterialFrame, String),
    pub outcome: OrderOutcome,
    pub frames: Vec<Frame>,
    /// Отсчёты гироскопа, пришедшие с прошлого шага.
    pub gyro: Vec<Gyro>,
}

/// «Приложение»: бэкенд, приёмники кадров и подписка на гироскоп.
pub struct App {
    pub rig: Rig,
    primary: ViewfinderFrames,
    secondary: ViewfinderFrames,
    gyro: GyroSubscription,
    gyro_after_ns: i64,
}

impl App {
    fn new(source: Arc<dyn CameraSource>, journal: PathBuf) -> Self {
        let gyro = source
            .services()
            .motion
            .expect("движение в сцене")
            .start_gyro(GyroRequest {
                rate: SensorRate::new(std::num::NonZeroU32::new(400).expect("частота")),
                retained: Duration::from_secs(5),
            })
            .expect("гироскоп");
        let rig = Rig::over(source, journal);
        let primary = rig.primary.viewfinder();
        let secondary = rig.secondary.viewfinder();
        Self {
            rig,
            primary,
            secondary,
            gyro,
            gyro_after_ns: 0,
        }
    }

    /// Забирает всё, что лежит в обоих приёмниках.
    pub fn take_frames(&mut self) -> Vec<Frame> {
        let mut frames = Vec::new();
        for viewfinder in [&self.primary, &self.secondary] {
            while let Some(seen) = take(viewfinder) {
                frames.push(Frame {
                    camera: seen.camera,
                    timestamp_ns: seen.timestamp_ns,
                    bytes: seen.bytes,
                    details: format!("{:?}", seen.details),
                    full_result: seen.full_result,
                    loss: format!("{:?}", seen.loss),
                });
            }
        }
        frames
    }

    fn new_gyro(&mut self) -> Vec<Gyro> {
        let samples = self.gyro.ring().samples_between(
            BoottimeNanos::from_nanos(self.gyro_after_ns),
            BoottimeNanos::from_nanos(i64::MAX),
        );
        let fresh: Vec<Gyro> = samples
            .iter()
            .filter(|sample| sample.time.as_nanos() > self.gyro_after_ns)
            .map(|sample| {
                let velocity = sample.velocity;
                (
                    sample.time.as_nanos(),
                    [velocity.x_rad_per_s, velocity.y_rad_per_s, velocity.z_rad_per_s].map(f32::to_bits),
                )
            })
            .collect();
        if let Some(&(last, _)) = fresh.last() {
            self.gyro_after_ns = last;
        }
        fresh
    }
}

type Job = Box<dyn FnOnce(&mut App) + Send>;

/// Как разыгрывается темп телефона (E51).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tempo {
    #[default]
    Even,
    Phone,
}

/// Настройки прогона водителя.
pub struct Run {
    pub tempo: Tempo,
    pub segment: MaterialSegment,
    /// Искусственная медлительность диска.
    pub read_delay: Duration,
}

impl Default for Run {
    fn default() -> Self {
        Self {
            tempo: Tempo::Even,
            segment: MaterialSegment::Whole,
            read_delay: Duration::ZERO,
        }
    }
}

pub struct Driver {
    pub feed: Arc<dyn SteppedFeed>,
    time: SharedTimeSource,
    /// Брошенный водитель (паника теста) распускает очередь и не держит потоки.
    table: DismissOnDrop,
    jobs: Sender<Job>,
    app: SeatedThread<()>,
    journal: PathBuf,
}

impl Driver {
    /// Открывает сцену, берёт управление и запускает «приложение» за столом очереди ходов.
    pub fn start(scene: &Scene, label: &str, run: &Run) -> Self {
        let journal = scene.root.0.join(format!("replay-{label}.jsonl"));
        let mut config = config(&journal);
        config.read_delay = run.read_delay;
        let source =
            open_scene_source(&VirtualDevicePlan::single(scene.directory()), config).expect("сцена открывается");
        let feed = source.stepped_feed().expect("проигрыватель умеет по шагам");
        feed.take_control(run.segment).expect("управление отдано");
        if run.tempo == Tempo::Phone {
            feed.follow_phone_tempo().expect("в сцене есть записи темпа");
        }
        let time = source.time();
        let table = TurnTable::new(
            Arc::clone(&time),
            TurnLimits {
                longest_turn: Duration::from_secs(20),
                most_rounds: 500,
            },
        );
        let (jobs, inbox) = channel::<Job>();
        let app_journal = journal.clone();
        let app = table
            .spawn("app", move || {
                let mut app = App::new(source, app_journal);
                while let Ok(job) = turns::recv(&inbox) {
                    job(&mut app);
                }
            })
            .expect("поток приложения");
        Self {
            feed,
            time,
            table: DismissOnDrop(table),
            jobs,
            app,
            journal,
        }
    }

    pub fn settle(&self) {
        self.table.0.settle().expect("потоки успокаиваются");
    }

    /// Выполняет `job` на потоке приложения и дожидается тишины.
    pub fn on_app<Output: Send + 'static>(&self, job: impl FnOnce(&mut App) -> Output + Send + 'static) -> Output {
        let (answer, answered) = channel();
        self.jobs
            .send(Box::new(move |app| {
                answer.send(job(app)).expect("водитель ждёт ответа");
            }))
            .expect("приложение живо");
        self.settle();
        answered.try_recv().expect("задание выполнено за свой ход")
    }

    /// Открывает камеру и пускает кадры.
    pub fn start_camera(&self, id: &'static str) {
        self.on_app(move |app| {
            app.rig.start(id);
        });
    }

    pub fn now_ns(&self) -> i64 {
        self.time.boottime().expect("часы сцены").as_nanos()
    }

    /// Ближайший кадр; пока его не просят, двигает часы, как это делал бы тик экрана.
    pub fn next_due(&self) -> Option<(BoottimeNanos, MaterialFrame, String)> {
        for _ in 0..400 {
            self.settle();
            match self.feed.upcoming() {
                UpcomingFrame::Due { at, frame, camera } => return Some((at, frame, camera.to_string())),
                UpcomingFrame::Finished => return None,
                UpcomingFrame::NotRequested => self
                    .feed
                    .advance_clock(BoottimeNanos::from_nanos(self.now_ns() + 5_000_000)),
            }
        }
        panic!("кадр так и не попросили");
    }

    /// Один шаг в порядке E69: часы → датчики → кадр.
    pub fn step(&self) -> Option<Step> {
        let (at, frame, camera) = self.next_due()?;
        self.feed.advance_clock(at);
        self.settle();
        self.feed.deliver_sensors();
        self.settle();
        self.feed.order_frame().expect("кадр ждёт заказа");
        self.settle();
        let outcome = self.feed.last_order();
        let (frames, gyro) = self.on_app(|app| (app.take_frames(), app.new_gyro()));
        Some(Step {
            ordered: (frame, camera),
            outcome,
            frames,
            gyro,
        })
    }

    /// Все шаги до конца отрезка.
    pub fn play(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        while let Some(step) = self.step() {
            steps.push(step);
            assert!(steps.len() < 1_000, "отрезок не кончается");
        }
        steps
    }

    /// Закрывает «приложение» по очереди ходов и отдаёт строки журнала прогона без заголовка (в нём пути).
    pub fn finish(self) -> Vec<serde_json::Value> {
        let Self {
            table,
            jobs,
            app,
            journal,
            ..
        } = self;
        drop(jobs);
        for _ in 0..1_000 {
            table.0.settle().expect("приложение закрывается");
            if app.is_finished() {
                break;
            }
        }
        drop(table);
        app.join().expect("поток приложения цел");
        without_header(&journal)
    }
}

fn without_header(journal: &Path) -> Vec<serde_json::Value> {
    read_journal(journal)
        .into_iter()
        .filter(|line| line["kind"] != "raw_scene")
        .collect()
}
