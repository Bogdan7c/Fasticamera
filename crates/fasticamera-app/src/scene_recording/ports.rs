//! Граница службы сцены с платформой: всё, что зависит от Android, потока камеры, датчиков и микрофона, приходит
//! сюда портами. Android-реализации пишет сборка приложения (P7b), на ПК и в тестах — подделки.
//!
//! Служба сцены знает только эти контракты: ни какой поток камеры, ни какая очередь, ни какой датчик стоят за
//! ними, она не видит (правило 3 `AGENTS.md`).

use std::sync::Arc;

use camera_android::{FullResultCopyMode, FullResultCopySwitch};
use camera_contract::frame_passport::FrameSequence;
use raw_series::scene::SceneStream;
use raw_series_recorder::{AudioSender, ConfigSnapshot, ScenePorts, SensorFeed, StreamInput};
use thiserror::Error;

use super::warm_up::DenoiseMemory;
use super::white::SceneWhite;

/// Можно ли снимать сцену с потока камеры сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamAvailability {
    /// Поток идёт, кадры читаются процессором, очередь рекордера подключена.
    Ready,
    /// Потока камеры нет (камера не открыта, поток не запущен).
    NoStream,
    /// Поток создан без чтения кадров процессором: его надо пересобрать (это делает платформа при включении
    /// тумблера «RAW Scene», E100).
    CpuReadNotEnabled,
    /// Поток собран, когда очередь рекордера подключена не была, и буферов под неё в пуле камеры нет: сцена отнимала бы
    /// их у видоискателя. Его тоже надо пересобрать.
    QueueNotInPool,
}

/// Размер и частота кадров потока: из них считается, на сколько секунд хватит предела объёма.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameBudget {
    /// Сколько байт занимает кадр в файле сцены (весь буфер камеры, E86), как его считает сам рекордер
    /// (`raw_series_recorder::record_bytes_per_frame`: с добавкой до блока записи). Платформа считает по паспорту
    /// потока, пока настоящий буфер ещё не читали, поэтому это номинал: настоящий размер рекордер знает по первому кадру.
    pub bytes_per_frame: u64,
    /// Номинальная частота кадров потока.
    pub frames_per_second: u32,
}

/// Почему платформа не отдала вход потока сцене.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StreamHandoverRefusal {
    /// Поток не годится для сцены (см. [`StreamAvailability`]).
    #[error("поток камеры не готов к сцене: {0:?}")]
    NotReady(StreamAvailability),
    /// Потребитель очереди уже отдан прошлой сцене и свежий не подключён: так не должно быть, пока включён
    /// тумблер, поэтому это явная причина, а не «нет кадров».
    #[error("потребитель очереди кадров не подключён")]
    NoConsumerAttached,
}

/// Потоки кадров камеры для сцены.
///
/// Потребитель очереди «ни одного молча» ОДНОРАЗОВЫЙ: рекордер забирает его на сцену и уничтожает в конце или при
/// отказе. Пул буферов камеры считается по подключённым потребителям только при старте потока, поэтому, пока
/// тумблер включён, к потоку ВСЕГДА подключён ровно один свежий потребитель. Служба сцены обещает: после каждой
/// сцены и каждого отказа старта она зовёт [`Self::attach_fresh_consumer`] по каждому забранному входу.
pub trait SceneStreamSource: Send + Sync {
    /// Состояние потока (дешёвый вопрос: зовётся при подсчёте готовности).
    fn availability(&self, stream: SceneStream) -> StreamAvailability;

    /// Размер кадра и частота; `None` — потока нет или паспорт ещё не известен.
    fn frame_budget(&self, stream: SceneStream) -> Option<FrameBudget>;

    /// Нижняя оценка номера кадра, который хаб потока опубликует следующим (`RawFrameStream`: число уже
    /// опубликованных кадров). Граница сцены выбирается впереди неё; ошибка в меньшую сторону лечится ответом
    /// «граница пройдена». `None` — потока нет.
    fn next_frame_sequence(&self, stream: SceneStream) -> Option<FrameSequence>;

    /// Отдаёт вход потока рекордеру: подключённый потребитель очереди и порт чтения буфера.
    fn take_input(&self, stream: SceneStream) -> Result<StreamInput, StreamHandoverRefusal>;

    /// Подключает свежего потребителя очереди на следующую сцену (после того как прежнего уничтожил рекордер).
    fn attach_fresh_consumer(&self, stream: SceneStream);
}

/// Датчики сцены не открылись.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct SensorsRefusal {
    pub message: String,
}

/// Источники датчиков сцены: гироскоп, гравитация, акселерометр, необработанные и свет у задней камеры.
pub trait SceneSensorSource: Send + Sync {
    /// Открывает источники на сцену. Подписки живут, пока живут источники, и выключают датчики при закрытии
    /// сцены. Отказ — сцена не начинается: без датчиков физику не воспроизвести (FR76).
    fn open_feeds(&self) -> Result<Vec<SensorFeed>, SensorsRefusal>;
}

/// То, что держит захват микрофона включённым: сброс останавливает захват.
pub struct AudioCapture {
    _guard: Box<dyn Send>,
}

impl AudioCapture {
    /// Захват живёт, пока живёт `guard`.
    pub fn new(guard: impl Send + 'static) -> Self {
        Self {
            _guard: Box::new(guard),
        }
    }
}

/// Итог попытки открыть сырой звук.
pub enum AudioStartOutcome {
    /// Захват идёт: блоки уходят в `AudioSender`.
    Started(AudioCapture),
    /// Микрофон недоступен (нет разрешения, занят). Вход звука возвращается, служба сама запишет в сцену пометку
    /// «захват не удался»: тишины без пояснения в сцене не бывает.
    Unavailable { message: String, sender: AudioSender },
}

/// Сырой звук микрофона до обработки приложения (E88).
pub trait SceneAudioSource: Send + Sync {
    /// Открывает захват; платформа сама объявляет формат (`AudioSender::open`) и толкает блоки.
    fn start_capture(&self, sender: AudioSender) -> AudioStartOutcome;
}

/// Переключатель копии полного ответа камеры (она дорогая и нужна только на время сцены).
pub trait FullResultCopyPort: Send + Sync {
    fn set_mode(&self, mode: FullResultCopyMode);
}

impl FullResultCopyPort for FullResultCopySwitch {
    fn set_mode(&self, mode: FullResultCopyMode) {
        FullResultCopySwitch::set_mode(self, mode);
    }
}

/// Снимки конфигурации, с которыми идёт сцена: настройки, конфиг запуска, вид, профили устройства.
pub trait SceneConfigSource: Send + Sync {
    /// Части конфигурации в виде JSON-текста (белое добавляет сама служба: оно не конфиг, а вход). Пустой список
    /// допустим: формат не требует частей.
    fn snapshots(&self) -> Vec<ConfigSnapshot>;
}

/// Белое сцены: что держит камера прямо сейчас (FR86). Платформа его не знает: источник собирает сборка экрана по
/// ручке камеры (см. [`CameraWhiteSource`](super::white::CameraWhiteSource)).
pub trait SceneWhiteSource: Send + Sync {
    /// `None` — камеры нет: белого не узнать, а сцена без белого воспроизвелась бы с другим белым.
    fn current_white(&self) -> Option<SceneWhite>;
}

/// Память шумодава: от неё зависит длина разгона сцены (`warm_up`, FR94).
pub trait SceneDenoiseMemorySource: Send + Sync {
    /// Самая длинная память шумодава среди ВСЕХ его сил, в кадрах. Сила может смениться посреди сцены
    /// (автоматическая политика), поэтому разгон считается по худшему случаю, а не по включённой на старте силе.
    fn longest_memory(&self) -> DenoiseMemory;
}

/// Всё, что платформа даёт службе сцены.
#[derive(Clone)]
pub struct ScenePlatform {
    pub streams: Arc<dyn SceneStreamSource>,
    /// Порты рекордера: место, часы, накопитель, потери потока, нагрев, описания камер.
    pub recorder_ports: ScenePorts,
    pub sensors: Arc<dyn SceneSensorSource>,
    pub audio: Arc<dyn SceneAudioSource>,
    pub full_result_copy: Arc<dyn FullResultCopyPort>,
    pub config: Arc<dyn SceneConfigSource>,
    /// Память шумодава для вычисления длины разгона.
    pub denoise_memory: Arc<dyn SceneDenoiseMemorySource>,
}
