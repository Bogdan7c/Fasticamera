//! Сессия камеры глазами бэкенда: свой поток подачи, его управление и эпоха потока кадров.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use camera_contract::ids::CameraId;
use camera_contract::stream::ResolvedStream;
use camera_core::backend::{DeviceGeneration, SessionGeneration};
use camera_core::request_controls::RequestControls;
use camera_source::FrameMemoryError;
use raw_frame_stream::{RawFrameProducer, StreamEpoch};
use scene_inputs::SceneStream;
use shell_contract::turns;

use super::director::Director;
use super::feeder::Feeder;
use super::stage::Stage;
use super::transport::lock_director;
use crate::journal::StreamRole;
use crate::material::{MaterialFrame, SceneMaterial, SceneRun};
use crate::timeline::SceneName;

/// Откуда сессия берёт кадры.
pub(crate) struct FeedSource {
    pub(crate) material: Arc<SceneMaterial>,
    pub(crate) stream: SceneStream,
    pub(crate) director: Arc<Mutex<Director>>,
}

impl FeedSource {
    pub(crate) fn scene(&self) -> SceneName {
        self.material.name()
    }

    pub(crate) fn run(&self, run: usize) -> Option<&SceneRun> {
        self.material.runs(self.stream).get(run)
    }

    /// Отрезок кадра `index` списка.
    pub(crate) fn run_of_shot(&self, index: usize) -> Option<&SceneRun> {
        let playlist = Arc::clone(lock_director(&self.director).playlist());
        playlist.shots.get(index).and_then(|shot| self.run(shot.run))
    }

    /// Может ли поток отрезка `one` нести кадры отрезка `other`: тот же паспорт и та же раскладка кадра.
    pub(crate) fn same_passport(&self, one: usize, other: usize) -> bool {
        let layout = |run: &SceneRun| run.frames().next().map(|frame| frame.layout);
        match (self.run(one), self.run(other)) {
            (Some(one), Some(other)) => one.passport == other.passport && layout(one) == layout(other),
            _ => false,
        }
    }

    /// Кадр материала по месту в списке.
    pub(crate) fn frame(&self, run: usize, item: usize) -> Option<&MaterialFrame> {
        match self.run(run)?.items.get(item)? {
            crate::material::MaterialItem::Frame(frame) => Some(frame),
            crate::material::MaterialItem::Gap(_) => None,
        }
    }
}

/// Что поток подачи обязан сделать.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Orders {
    pub(crate) stop: bool,
    /// Стоит ли повторяющийся запрос: без него кадры не идут.
    pub(crate) requesting: bool,
    pub(crate) role: StreamRole,
    /// Растёт, когда запрос возобновлён после остановки: время материала считается заново.
    pub(crate) resumes: u64,
}

/// Приказы потоку подачи и побудка.
#[derive(Debug)]
pub(crate) struct Control {
    orders: Mutex<Orders>,
    wake: Condvar,
}

impl Control {
    fn new(role: StreamRole) -> Self {
        Self {
            orders: Mutex::new(Orders {
                stop: false,
                requesting: false,
                role,
                resumes: 0,
            }),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn orders(&self) -> Orders {
        *self.lock()
    }

    pub(crate) fn change(&self, change: impl FnOnce(&mut Orders)) {
        change(&mut self.lock());
        self.wake.notify_all();
    }

    /// Ждёт `timeout` или любого нового приказа; под пошаговым водителем — следующего своего хода.
    pub(crate) fn pause(&self, wait: &turns::Wait, timeout: Duration) {
        let orders = self.lock();
        if orders.stop {
            return;
        }
        // Побудка до срока — это и есть цель: вызывающий перечитает приказы.
        drop(wait.sleep_at_most(&self.orders, &self.wake, orders, Some(timeout)));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Orders> {
        self.orders.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Почему сессия не начата.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionError {
    #[error(transparent)]
    Memory(#[from] FrameMemoryError),
    #[error("поток подачи не запустился: {0}")]
    Thread(#[from] std::io::Error),
    #[error("в отрезке сцены нет ни одного кадра")]
    NoFrames,
    #[error("поток кадров не принимает ещё одну тёплую камеру (предел {limit})")]
    StandbyLimit { limit: u32 },
}

/// Что передать новой сессии.
pub(crate) struct SessionStart {
    pub(crate) role: StreamRole,
    pub(crate) camera: CameraId,
    pub(crate) generation: SessionGeneration,
    pub(crate) producer: RawFrameProducer,
    pub(crate) source: Arc<FeedSource>,
    /// Кадр списка, с которого пойдёт сессия: по его отрезку собирается паспорт первого потока.
    pub(crate) index: usize,
    /// Камера записи, которую играет эта камера (при подмене отличается от `camera`).
    pub(crate) source_camera: CameraId,
    /// Поколение устройства: им называется отказ устройства.
    pub(crate) device: DeviceGeneration,
    /// Что просил движок: сверяется с записанным и при настройке, и при обмене с тёплой.
    pub(crate) stream: ResolvedStream,
}

/// Сессия камеры. Сброс останавливает поток подачи и заканчивает поток кадров.
pub(crate) struct Session {
    pub(crate) control: Arc<Control>,
    epoch: Arc<AtomicU64>,
    pub(crate) producer: RawFrameProducer,
    pub(crate) camera: CameraId,
    pub(crate) source: Arc<FeedSource>,
    /// Что просил движок у этой сессии: поток и последний повторяющийся запрос.
    pub(crate) asked_stream: ResolvedStream,
    pub(crate) asked_controls: Option<RequestControls>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// Начинает поток кадров, выделяет пул и запускает подачу (кадры пойдут с повторяющимся запросом).
    pub(crate) fn start(stage: &Arc<Stage>, start: SessionStart) -> Result<Self, SessionError> {
        let control = Arc::new(Control::new(start.role));
        let feeder = Feeder::open(Arc::clone(stage), Arc::clone(&control), &start)?;
        let epoch = feeder.epoch_cell();
        let builder = std::thread::Builder::new().name(format!("replay-feed-{}", start.camera));
        let thread = turns::spawn(builder, move || feeder.run())?;
        Ok(Self {
            control,
            epoch,
            producer: start.producer,
            camera: start.camera,
            source: start.source,
            asked_stream: start.stream,
            asked_controls: None,
            thread: Some(thread),
        })
    }

    /// Эпоха потока кадров, идущего сейчас.
    pub(crate) fn epoch(&self) -> StreamEpoch {
        StreamEpoch(self.epoch.load(Ordering::Acquire))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.control.change(|orders| orders.stop = true);
        if let Some(thread) = self.thread.take()
            && turns::join(thread).is_err()
        {
            tracing::error!(camera = %self.camera, "поток подачи кадров завершился паникой");
        }
    }
}
