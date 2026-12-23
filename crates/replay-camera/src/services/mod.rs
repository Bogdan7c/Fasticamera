//! Службы телефона из сцены: датчики движения, ориентация, нагрев и звук (план flight-recorder, сессия sim-08).
//!
//! Все метки переводятся на часы ПК только отрезками [`PlaybackTimeline`]: отрезки начинает подача кадров, службы их
//! читают. Отсчёт отдаётся тогда, когда его метка наступила; кадр подаётся позже на задержку доставки, поэтому
//! стабилизатор получает гироскоп раньше кадра.
//!
//! * [`motion`] — гироскоп и гравитация;
//! * [`orientation`] — ориентация по акселерометру тем же классификатором, что на телефоне;
//! * [`thermal`] — нагрев;
//! * [`audio`] — звук сцены вместо микрофона.
//!
//! Под пошаговым водителем датчики и нагрев отдаются только по заказу — [`stepped`].
//!
//! Питания в наборе служб источника нет: настольная сборка ставит свою заглушку.

mod audio;
mod audio_track;
mod cursor;
mod library;
mod motion;
mod orientation;
mod stepped;
mod thermal;
mod worker;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use android_shell::config::{ShellConfig, ValidatedShellConfig};
use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind, SourceEventListener, SourceServices};
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::motion::MotionSource;
use shell_contract::thermal::ThermalSource;
use thiserror::Error;

pub use library::ServiceScene;
pub(crate) use stepped::SensorTarget;
pub(crate) use worker::SensorPump;

use self::library::SceneTracks;
use self::stepped::SensorClock;
use self::worker::Worker;
use crate::scene_time::SceneTime;
use crate::timeline::{Leg, PlaybackTimeline, SceneName};

/// Настройки служб.
#[derive(Debug, Clone, Copy)]
pub struct ServicesConfig {
    /// Шаг потока датчиков: на столько отсчёт может опоздать (много меньше задержки доставки кадра, 40 мс).
    pub sensor_tick: Duration,
    /// Сколько истории перед началом отрезка получает подписка, открытая до него: на телефоне датчик к первому кадру
    /// уже работал, и стабилизатору нужны отсчёты раньше экспозиции первого кадра.
    pub prehistory: Duration,
    /// Как часто проверять смену нагрева.
    pub thermal_tick: Duration,
    /// Дрожание меток звука, которое не считается дырой: метки блоков телефона гуляют на несколько миллисекунд.
    pub audio_gap_tolerance: Duration,
    /// Длина блока тишины там, где у сцены звука нет.
    pub audio_silence_block: Duration,
}

impl Default for ServicesConfig {
    fn default() -> Self {
        Self {
            sensor_tick: Duration::from_millis(2),
            prehistory: Duration::from_millis(200),
            thermal_tick: Duration::from_millis(100),
            audio_gap_tolerance: Duration::from_millis(30),
            audio_silence_block: Duration::from_millis(20),
        }
    }
}

/// Почему службы не открылись.
#[derive(Debug, Error)]
pub enum ServicesError {
    #[error("сцена {directory}: {reason}", directory = directory.display())]
    Scene { directory: PathBuf, reason: String },
    #[error("настройки оболочки по умолчанию не прошли проверку: {0}")]
    ShellConfig(String),
}

/// Кто принимает события; пусто до `start_events`.
type ListenerSlot = Mutex<Option<Arc<dyn SourceEventListener>>>;

/// Общее для служб и их потоков.
struct Context {
    scenes: Vec<SceneTracks>,
    timeline: PlaybackTimeline,
    /// Часы сцены: по ним наступают отсчёты и блоки звука.
    time: Arc<SceneTime>,
    notices: NoticeBoard,
    config: ServicesConfig,
    /// Настройки датчиков телефона по умолчанию: частота и пороги ориентации, длина истории гравитации.
    shell: ValidatedShellConfig,
    listener: ListenerSlot,
    /// Часы датчиков: свои под пошаговым водителем.
    sensor_clock: SensorClock,
}

impl Context {
    fn scene(&self, name: &SceneName) -> Option<&SceneTracks> {
        self.scenes.iter().find(|scene| &scene.name == name)
    }

    /// Идущий отрезок и дорожки его сцены; `None` — ничего ещё не играло или такой сцены службам не давали.
    fn current(&self) -> Option<(Leg, &SceneTracks)> {
        let leg = self.timeline.current()?;
        match self.scene(&leg.scene) {
            Some(scene) => Some((leg, scene)),
            None => {
                self.raise(
                    "services.scene",
                    NoticeKind::Unavailable,
                    "датчиков и звука сцены нет: службам она неизвестна",
                );
                None
            }
        }
    }

    fn listener(&self) -> Option<Arc<dyn SourceEventListener>> {
        self.listener.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Пометка на доске; повтор той же пометки доску не меняет.
    fn raise(&self, key: &str, kind: NoticeKind, text: impl Into<String>) {
        self.notices.raise(Notice {
            key: NoticeKey::new(key),
            kind,
            text: text.into(),
        });
    }
}

/// Службы телефона из сцен. Пока значение живо, идут события нагрева; датчики и звук живут своими подписками.
pub struct ReplayServices {
    context: Arc<Context>,
    motion: Option<Arc<motion::SceneMotion>>,
    thermal_events: Mutex<Option<ThermalEvents>>,
}

/// Отдача смен нагрева: насос и поток, зовущий его в живом режиме.
struct ThermalEvents {
    pump: Arc<SensorPump>,
    _worker: Worker,
}

impl ReplayServices {
    /// Метка сцены кадра с меткой прогона `pc_ns` по последнему игравшему отрезку.
    pub(crate) fn played_scene_time(&self, pc_ns: i64) -> Option<i64> {
        self.context.timeline.played_scene_time(pc_ns)
    }

    /// Читает датчики и индекс звука каждой сцены.
    ///
    /// `scenes` — по первой сцене берётся нагрев до начала показа.
    pub fn open(
        scenes: &[ServiceScene],
        timeline: PlaybackTimeline,
        notices: NoticeBoard,
        time: Arc<SceneTime>,
        config: ServicesConfig,
    ) -> Result<Self, ServicesError> {
        let scenes = scenes.iter().map(SceneTracks::load).collect::<Result<Vec<_>, _>>()?;
        let shell = ShellConfig::default()
            .validate()
            .map_err(|error| ServicesError::ShellConfig(error.to_string()))?;
        let context = Arc::new(Context {
            scenes,
            timeline,
            time,
            notices,
            config,
            shell,
            listener: Mutex::new(None),
            sensor_clock: SensorClock::default(),
        });
        let has_motion = context
            .scenes
            .iter()
            .any(|scene| !(scene.gyro.is_empty() && scene.gravity.is_empty() && scene.accelerometer.is_empty()));
        let motion = has_motion.then(|| Arc::new(motion::SceneMotion::new(Arc::clone(&context))));
        Ok(Self {
            context,
            motion,
            thermal_events: Mutex::new(None),
        })
    }

    /// Службы для настольной сборки. `None` — у сцен этого нет.
    pub fn services(&self) -> SourceServices {
        let has_thermal = self.context.scenes.iter().any(|scene| scene.thermal.is_some());
        let has_audio = self.context.scenes.iter().any(|scene| scene.audio.is_some());
        SourceServices {
            motion: self.motion.clone().map(|motion| motion as Arc<dyn MotionSource>),
            thermal: has_thermal
                .then(|| Arc::new(thermal::SceneThermal::new(Arc::clone(&self.context))) as Arc<dyn ThermalSource>),
            audio: has_audio.then(|| {
                Arc::new(audio::SceneMicrophone::new(Arc::clone(&self.context))) as Arc<dyn AudioCaptureService>
            }),
        }
    }

    /// Отдаёт смену нагрева, если она наступила; до `start_events` отдавать некому.
    fn run_thermal_events(&self) {
        let pump = self
            .thermal_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|events| Arc::clone(&events.pump));
        // Замок отпущен: насос зовёт слушателя приложения.
        if let Some(pump) = pump {
            pump.run();
        }
    }

    /// Начинает отдавать события: ориентацию (по живым подпискам) и нагрев.
    pub fn start_events(&self, listener: Arc<dyn SourceEventListener>) {
        *self.context.listener.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
        let mut events = self.thermal_events.lock().unwrap_or_else(PoisonError::into_inner);
        match thermal::spawn_events(Arc::clone(&self.context)) {
            Ok((pump, worker)) => *events = Some(ThermalEvents { pump, _worker: worker }),
            Err(error) => {
                tracing::error!(%error, "поток событий нагрева не запустился");
                self.context.raise(
                    "thermal.events",
                    NoticeKind::Unavailable,
                    "смены нагрева из сцены не приходят: поток не запустился",
                );
            }
        }
    }
}
