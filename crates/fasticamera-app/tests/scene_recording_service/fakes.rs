//! Подделки платформы и рендера для службы RAW-сцены. Всё настоящее, кроме «железа»: рекордер, хаб кадров, очередь,
//! формат сцены и журнал. Подделаны только камера (кадры с байтами), связь с рендером (скриптуемые ответы), датчики,
//! микрофон, копия ответа камеры, конфиг и белое.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_android::FullResultCopyMode;
use camera_contract::frame_passport::FrameSequence;
use fasticamera::scene_recording::{
    AudioCapture, AudioStartOutcome, BoundaryAnswer, BoundaryTicket, DenoiseMemory, FrameBudget, FullResultCopyPort,
    RenderLinkError, SceneAudioSource, SceneConfigSource, SceneDenoiseMemorySource, SceneRenderLink, SceneSensorSource,
    SceneStreamSource, SceneWhite, SceneWhiteSource, SensorsRefusal, StreamAvailability, StreamHandoverRefusal,
};
use raw_series::scene::{ConfigPart, SceneStream};
use raw_series_recorder::{AudioSender, ConfigSnapshot, SensorFeed, StreamInput};
use render_loop::viewfinder::{
    SceneFrameStamp, SceneMemoryOwner, SceneMemoryResetEvent, SceneMemoryStream, SceneOwnerReset, SceneRequestId,
    SceneSecondaryResetEvent, SecondaryResetTiming,
};

use super::common::{BUFFER_BYTES, CameraSide};

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- Память шумодава ------------------------------------------------------------------------------------------

/// Память шумодава для разгона: короткая по умолчанию (1 кадр), чтобы разгон стенда определял минимум из конфига.
pub struct FakeDenoiseMemory {
    pub frames: AtomicU32,
}

impl FakeDenoiseMemory {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            frames: AtomicU32::new(1),
        })
    }
}

impl SceneDenoiseMemorySource for FakeDenoiseMemory {
    fn longest_memory(&self) -> DenoiseMemory {
        DenoiseMemory::from_limit_frames(self.frames.load(Ordering::SeqCst) as f32).expect("память стенда допустима")
    }
}

// ---- Потоки камеры --------------------------------------------------------------------------------------------

/// Поток камеры для службы: ровно один свежий потребитель очереди всегда подключён (как у приложения).
pub struct FakeStreams {
    camera: Arc<CameraSide>,
    consumer: Mutex<Option<raw_frame_stream::LosslessFrames>>,
    pub availability: Mutex<StreamAvailability>,
    /// Сколько раз платформу просили подключить свежего потребителя.
    pub fresh_consumers_attached: AtomicUsize,
    /// Сколько раз служба забрала вход потока.
    pub inputs_taken: AtomicUsize,
    /// Номинальная частота кадров, которую поток называет службе (как паспорт потока у платформы).
    pub frames_per_second: AtomicU32,
}

impl FakeStreams {
    pub fn new(camera: Arc<CameraSide>) -> Arc<Self> {
        let consumer = camera.take_lossless();
        Arc::new(Self {
            camera,
            consumer: Mutex::new(Some(consumer)),
            availability: Mutex::new(StreamAvailability::Ready),
            fresh_consumers_attached: AtomicUsize::new(0),
            inputs_taken: AtomicUsize::new(0),
            frames_per_second: AtomicU32::new(60),
        })
    }

    /// Подключён ли сейчас потребитель очереди (после сцены и после отказа старта он обязан быть).
    pub fn has_consumer(&self) -> bool {
        locked(&self.consumer).is_some()
    }
}

impl SceneStreamSource for FakeStreams {
    fn availability(&self, stream: SceneStream) -> StreamAvailability {
        match stream {
            SceneStream::Main => *locked(&self.availability),
            SceneStream::Secondary => StreamAvailability::NoStream,
        }
    }

    fn frame_budget(&self, stream: SceneStream) -> Option<FrameBudget> {
        (stream == SceneStream::Main).then_some(FrameBudget {
            bytes_per_frame: BUFFER_BYTES as u64,
            frames_per_second: self.frames_per_second.load(Ordering::SeqCst),
        })
    }

    fn next_frame_sequence(&self, stream: SceneStream) -> Option<FrameSequence> {
        (stream == SceneStream::Main).then(|| FrameSequence(self.camera.offered.load(Ordering::SeqCst)))
    }

    fn take_input(&self, stream: SceneStream) -> Result<StreamInput, StreamHandoverRefusal> {
        if stream != SceneStream::Main {
            return Err(StreamHandoverRefusal::NotReady(StreamAvailability::NoStream));
        }
        let frames = locked(&self.consumer)
            .take()
            .ok_or(StreamHandoverRefusal::NoConsumerAttached)?;
        self.inputs_taken.fetch_add(1, Ordering::SeqCst);
        Ok(StreamInput {
            stream,
            frames,
            frame_bytes: self.camera.frame_bytes_port(),
        })
    }

    fn attach_fresh_consumer(&self, stream: SceneStream) {
        if stream != SceneStream::Main {
            return;
        }
        let mut slot = locked(&self.consumer);
        assert!(
            slot.is_none(),
            "служба подключила второго потребителя к уже подключённому потоку"
        );
        *slot = Some(self.camera.take_lossless());
        self.fresh_consumers_attached.fetch_add(1, Ordering::SeqCst);
    }
}

// ---- Связь с рендером -----------------------------------------------------------------------------------------

/// Что рендер ответит на очередную границу.
#[derive(Debug, Clone)]
pub enum RenderScript {
    Armed,
    AlreadyPast {
        last_processed: u64,
    },
    Refused(&'static str),
    /// Рендер молчит.
    NoAnswer,
    /// Команду не удалось доставить.
    Undeliverable,
}

/// Подставная связь с рендером: ответы по сценарию, все команды записываются.
#[derive(Default)]
pub struct FakeRender {
    script: Mutex<VecDeque<RenderScript>>,
    answers: Mutex<Vec<(SceneRequestId, RenderScript)>>,
    pub boundaries: Mutex<Vec<(SceneRequestId, u64)>>,
    pub finished: Mutex<Vec<SceneRequestId>>,
    reset: Mutex<Option<SceneMemoryResetEvent>>,
    secondary_reset: Mutex<Option<SceneSecondaryResetEvent>>,
}

impl FakeRender {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Ответы на следующие границы по порядку; когда сценарий кончился — `Armed`.
    pub fn script(&self, answers: impl IntoIterator<Item = RenderScript>) {
        locked(&self.script).extend(answers);
    }

    /// Рендер сообщает «память сброшена перед кадром `frame`» для последнего запроса.
    pub fn fire_memory_reset(&self, camera: &CameraSide, frame: u64) {
        let (request, from) = *locked(&self.boundaries).last().expect("граница уже отправлена");
        let stamp = SceneFrameStamp {
            sequence: frame,
            sensor_timestamp_ns: camera.timestamp_of(frame).as_nanos(),
        };
        *locked(&self.reset) = Some(SceneMemoryResetEvent {
            request,
            from_sequence: from,
            frame: stamp,
            // Событие основной камеры называет только владельцев основного потока: вторая камера присылает своё.
            owners: SceneMemoryOwner::ALL
                .into_iter()
                .filter(|owner| owner.stream() == SceneMemoryStream::Main)
                .map(|owner| SceneOwnerReset { owner, frame: stamp })
                .collect(),
        });
    }

    /// Рендер сообщает «память второй камеры сброшена перед её кадром `frame`» для последнего запроса (событие второй
    /// камеры приходит отдельно от основного).
    pub fn fire_secondary_memory_reset(&self, frame: SceneFrameStamp, boundary_sensor_timestamp_ns: i64) {
        let (request, _) = *locked(&self.boundaries).last().expect("граница уже отправлена");
        *locked(&self.secondary_reset) = Some(SceneSecondaryResetEvent {
            request,
            boundary_sensor_timestamp_ns,
            frame,
            timing: SecondaryResetTiming::BeforeFirstSceneFrame,
            owners: SceneMemoryOwner::ALL
                .into_iter()
                .filter(|owner| owner.stream() == SceneMemoryStream::Secondary)
                .map(|owner| SceneOwnerReset { owner, frame })
                .collect(),
        });
    }

    pub fn last_boundary(&self) -> (SceneRequestId, u64) {
        *locked(&self.boundaries).last().expect("граница отправлена")
    }
}

impl SceneRenderLink for FakeRender {
    fn submit_boundary(&self, request: SceneRequestId, from: FrameSequence) -> Result<BoundaryTicket, RenderLinkError> {
        let answer = locked(&self.script).pop_front().unwrap_or(RenderScript::Armed);
        if matches!(answer, RenderScript::Undeliverable) {
            return Err(RenderLinkError::NotDelivered(
                "подделка: ящик рендера закрыт".to_owned(),
            ));
        }
        locked(&self.boundaries).push((request, from.0));
        locked(&self.answers).push((request, answer));
        Ok(BoundaryTicket::with_rejections_before(request, 0))
    }

    fn boundary_answer(&self, ticket: &BoundaryTicket) -> Option<BoundaryAnswer> {
        let answers = locked(&self.answers);
        let (_, script) = answers.iter().find(|(request, _)| *request == ticket.request)?;
        match script {
            RenderScript::Armed => Some(BoundaryAnswer::Armed),
            RenderScript::AlreadyPast { last_processed } => Some(BoundaryAnswer::AlreadyPast {
                last_processed: FrameSequence(*last_processed),
            }),
            RenderScript::Refused(why) => Some(BoundaryAnswer::Refused { why: (*why).to_owned() }),
            RenderScript::NoAnswer | RenderScript::Undeliverable => None,
        }
    }

    fn submit_finished(&self, request: SceneRequestId) -> Result<(), RenderLinkError> {
        locked(&self.finished).push(request);
        Ok(())
    }

    fn memory_reset_event(&self, request: SceneRequestId) -> Option<SceneMemoryResetEvent> {
        locked(&self.reset).clone().filter(|event| event.request == request)
    }

    fn secondary_memory_reset_event(&self, request: SceneRequestId) -> Option<SceneSecondaryResetEvent> {
        locked(&self.secondary_reset)
            .clone()
            .filter(|event| event.request == request)
    }
}

// ---- Остальные порты платформы ----------------------------------------------------------------------------------

pub struct NoSensors;

impl SceneSensorSource for NoSensors {
    fn open_feeds(&self) -> Result<Vec<SensorFeed>, SensorsRefusal> {
        Ok(Vec::new())
    }
}

/// Датчики, которые не открылись.
pub struct BrokenSensors;

impl SceneSensorSource for BrokenSensors {
    fn open_feeds(&self) -> Result<Vec<SensorFeed>, SensorsRefusal> {
        Err(SensorsRefusal {
            message: "подделка: датчики недоступны".to_owned(),
        })
    }
}

/// Микрофон: недоступен или открыт; флаг показывает, отпущен ли он.
pub struct FakeAudio {
    pub available: AtomicBool,
    pub released: Arc<AtomicBool>,
    pub started: AtomicUsize,
}

impl FakeAudio {
    pub fn new(available: bool) -> Arc<Self> {
        Arc::new(Self {
            available: AtomicBool::new(available),
            released: Arc::new(AtomicBool::new(false)),
            started: AtomicUsize::new(0),
        })
    }
}

/// Захват, который при сбросе отмечает «микрофон отпущен» и держит вход звука, как настоящий поток платформы.
struct MicrophoneHold {
    _sender: AudioSender,
    released: Arc<AtomicBool>,
}

impl Drop for MicrophoneHold {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

impl SceneAudioSource for FakeAudio {
    fn start_capture(&self, sender: AudioSender) -> AudioStartOutcome {
        if !self.available.load(Ordering::SeqCst) {
            return AudioStartOutcome::Unavailable {
                message: "подделка: нет разрешения на микрофон".to_owned(),
                sender,
            };
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        self.released.store(false, Ordering::SeqCst);
        AudioStartOutcome::Started(AudioCapture::new(MicrophoneHold {
            _sender: sender,
            released: Arc::clone(&self.released),
        }))
    }
}

/// Копия полного ответа камеры: журнал переключений.
#[derive(Default)]
pub struct RecordingCopy {
    pub modes: Mutex<Vec<FullResultCopyMode>>,
}

impl RecordingCopy {
    pub fn history(&self) -> Vec<FullResultCopyMode> {
        locked(&self.modes).clone()
    }
}

impl FullResultCopyPort for RecordingCopy {
    fn set_mode(&self, mode: FullResultCopyMode) {
        locked(&self.modes).push(mode);
    }
}

pub struct FakeConfig;

pub const SETTINGS_JSON: &str = r#"{"video":"4k60"}"#;

impl SceneConfigSource for FakeConfig {
    fn snapshots(&self) -> Vec<ConfigSnapshot> {
        vec![ConfigSnapshot {
            part: ConfigPart::AppSettings,
            json_text: SETTINGS_JSON.to_owned(),
        }]
    }
}

/// Белое камеры; `None` — камеры нет.
pub struct FakeWhite(pub Mutex<Option<SceneWhite>>);

impl SceneWhiteSource for FakeWhite {
    fn current_white(&self) -> Option<SceneWhite> {
        *locked(&self.0)
    }
}

/// Каталог, который тест создаёт сам: общий путь для сцен.
pub fn scenes_root(base: &std::path::Path) -> PathBuf {
    base.join("scenes")
}

/// Ждёт, пока `condition` станет истиной, до пяти секунд.
pub fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(std::time::Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Счётчик имён временных каталогов.
pub static UNIQUE: AtomicU64 = AtomicU64::new(0);
