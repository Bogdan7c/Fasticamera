//! Управление потоками кадров RAW-сцены на стороне приложения: тумблер → флаг чтения процессором и очередь рекордера
//! на обоих потоках (основной и вторичный `Dual-Cam`), перезапуск потока и выдача входа рекордеру.
//!
//! # Кто чем владеет
//! * [`RawFrameStream`] владеет решением «читать процессором» (на каждый `begin_stream`) и очередью без потерь.
//! * Здесь живут ТОЛЬКО потребители очереди — по одному на поток. Потребитель ОДНОРАЗОВЫЙ: рекордер забирает его на
//!   сцену и уничтожает в конце, поэтому после каждой сцены подключается свежий ([`SceneStreamSource::attach_fresh_consumer`]).
//!   Пул буферов камеры считается по подключённым потребителям только при создании потока, поэтому, пока тумблер
//!   включён, потребитель подключён ВСЕГДА, а при выключении снимается — пул возвращается «как сегодня» (E100, E63).
//! * Желание хранится здесь, а не вычисляется из настроек: источник один (`set_wanted`), и поток, который начнётся
//!   позже (смена режима, возвращение из фона), сразу получит верное решение без команд.
//!
//! # Порядок смены тумблера
//! 1. `set_wanted`: флаг + потребитель на обоих потоках (до любого `begin_stream`);
//! 2. `reconcile`/`ensure_matches`: если идущий поток собран иначе — перезапуск через движок.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use camera_contract::frame_passport::{FrameSequence, StreamPassport};
use raw_frame_stream::{CpuRead, CpuReadWanted, LosslessFrames, LosslessQueuePlan, RawFrameStream};
use raw_series::BufferLayout;
use raw_series::scene::SceneStream;
use raw_series_recorder::{StreamInput, record_bytes_per_frame};
use settings_contract::RawSceneSwitch;
use shell_contract::turns::Wait;

use super::frame_bytes::PlatformFrameBytes;
use super::restart::{RestartRequest, StreamRestarter};
use super::stream_port::{EnsureOutcome, RawSceneStreamPort, ReconcileOutcome};
use crate::scene_recording::{FrameBudget, SceneStreamSource, StreamAvailability, StreamHandoverRefusal};

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Параметры управления потоками (из секции `raw_scene` конфига запуска, ничего не зашито в коде).
#[derive(Debug, Clone, Copy)]
pub struct SceneStreamSettings {
    /// План очереди рекордера (глубина и кадры, которые рекордер держит на руках): считается в пул камеры.
    pub queue_plan: LosslessQueuePlan,
    /// Сколько порт чтения буфера ждёт acquire-fence кадра.
    pub fence_timeout: Duration,
    /// Сколько ждать, пока перезапущенный поток вернётся собранным как надо.
    pub rebuild_timeout: Duration,
    /// Шаг опроса потока при ожидании пересборки.
    pub rebuild_poll: Duration,
}

/// Где сейчас очередь рекордера одного потока.
enum ConsumerSlot {
    /// Потребителя нет (тумблер выключен или сцена его уничтожила и свежий ещё не подключён).
    Detached,
    /// Подключён, ждёт сцену.
    Attached(LosslessFrames),
    /// Забран сценой: он у рекордера, и до конца сцены слот пуст. Пока так, тумблер на поток не действует: поток,
    /// начатый посреди сцены (переворот), обязан читаться процессором, иначе продолжать сцену было бы не на чем.
    WithScene,
}

/// Один поток кадров и его потребитель очереди.
struct StreamSide {
    stream: RawFrameStream,
    consumer: Mutex<ConsumerSlot>,
    queue_plan: LosslessQueuePlan,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StreamSide {
    fn new(stream: RawFrameStream, queue_plan: LosslessQueuePlan) -> Self {
        Self {
            stream,
            consumer: Mutex::new(ConsumerSlot::Detached),
            queue_plan,
        }
    }

    /// Тумблер включён: флаг чтения и свежий потребитель (если слот свободен; у сцены он не отнимается).
    fn want_scene(&self) {
        self.stream.set_cpu_read_wanted(CpuReadWanted::Yes);
        let mut slot = locked(&self.consumer);
        if matches!(*slot, ConsumerSlot::Detached) {
            *slot = ConsumerSlot::Attached(self.stream.attach_lossless_consumer(self.queue_plan));
        }
    }

    /// Тумблер выключен: флаг снят, ждущий потребитель уничтожен. Идущую сцену это не трогает: и флаг, и потребитель
    /// остаются ей до конца, а снимет их [`Self::after_scene`].
    fn want_no_scene(&self) {
        let mut slot = locked(&self.consumer);
        if matches!(*slot, ConsumerSlot::WithScene) {
            return;
        }
        self.stream.set_cpu_read_wanted(CpuReadWanted::No);
        *slot = ConsumerSlot::Detached;
    }

    /// Сцена кончилась и свой потребитель уничтожила: слот приходит к тому, что тумблер хочет сейчас. `false` — вход
    /// этого потока сцене не отдавался, менять нечего.
    ///
    /// Желание спрашивается ПОД замком слота: тумблер, выключенный в этот же миг, либо уже виден здесь, либо найдёт
    /// слот подключённым и снимет потребителя сам ([`Self::want_no_scene`]).
    fn after_scene(&self, scene_wanted: impl FnOnce() -> bool) -> bool {
        let mut slot = locked(&self.consumer);
        if !matches!(*slot, ConsumerSlot::WithScene) {
            return false;
        }
        *slot = if scene_wanted() {
            ConsumerSlot::Attached(self.stream.attach_lossless_consumer(self.queue_plan))
        } else {
            // Тумблер выключили, пока шла сцена: следующий поток снова «как сегодня».
            self.stream.set_cpu_read_wanted(CpuReadWanted::No);
            ConsumerSlot::Detached
        };
        true
    }

    /// Собран ли идущий поток так, как хочет тумблер: чтение процессором и место в пуле под очередь рекордера.
    /// `None` — потока нет.
    fn built_as_wanted(&self, scene_wanted: bool) -> Option<bool> {
        let shown = self.stream.shown_cpu_read()?;
        let queue_fits = self.stream.shown_pool_fits_lossless_queues()?;
        Some(shown.is_enabled() == scene_wanted && queue_fits)
    }

    /// Собран ли идущий поток иначе, чем хочет тумблер; `false` и когда потока нет (следующий создастся верно).
    fn mismatches(&self, scene_wanted: bool) -> bool {
        self.built_as_wanted(scene_wanted) == Some(false)
    }

    /// Идёт ли поток и собран ли он как надо.
    fn matches_running(&self, scene_wanted: bool) -> bool {
        self.built_as_wanted(scene_wanted) == Some(true)
    }

    fn availability(&self) -> StreamAvailability {
        match self.stream.shown_cpu_read() {
            None => StreamAvailability::NoStream,
            Some(CpuRead::Disabled) => StreamAvailability::CpuReadNotEnabled,
            Some(CpuRead::Enabled) => match *locked(&self.consumer) {
                // Потребитель, подключённый уже ПОСЛЕ создания потока, пулом не учтён: такой поток тоже надо пересобрать.
                ConsumerSlot::Attached(_) if self.stream.shown_pool_fits_lossless_queues() == Some(false) => {
                    StreamAvailability::QueueNotInPool
                }
                ConsumerSlot::Attached(_) => StreamAvailability::Ready,
                ConsumerSlot::Detached | ConsumerSlot::WithScene => StreamAvailability::CpuReadNotEnabled,
            },
        }
    }
}

/// Размер буфера кадра по паспорту потока, пока настоящий кадр ещё не читали (для показа «RAW · N s» до сцены).
fn nominal_layout(passport: &StreamPassport) -> BufferLayout {
    use camera_contract::raw_format::RawFormat;
    let width = passport.buffer_size.width;
    let height = passport.buffer_size.height;
    // RAW10 упакован 4 пикселя в 5 байт, RAW16 — 2 байта на пиксель (то же правило, что у бюджета кольца потока).
    let row_stride_bytes = match passport.raw_format {
        RawFormat::Raw10 => width.saturating_mul(5) / 4,
        RawFormat::Raw16 => width.saturating_mul(2),
    };
    BufferLayout {
        format: passport.raw_format,
        width,
        height,
        row_stride_bytes,
        buffer_bytes: u64::from(row_stride_bytes) * u64::from(height),
    }
}

/// Управление потоками кадров сцены. См. документацию модуля.
pub struct SceneStreamControl {
    main: StreamSide,
    secondary: StreamSide,
    settings: SceneStreamSettings,
    wanted: Mutex<RawSceneSwitch>,
    /// Перезапуск потока: движок камеры создаётся позже потоков, поэтому порт подключается отдельным шагом.
    restarter: OnceLock<Arc<dyn StreamRestarter>>,
}

impl SceneStreamControl {
    /// `main` и `secondary` — потоки кадров приложения (клоны делят состояние с камерой и рендером). Тумблер сначала
    /// считается выключенным: до `set_wanted` поток «как сегодня».
    pub fn new(main: RawFrameStream, secondary: RawFrameStream, settings: SceneStreamSettings) -> Self {
        Self {
            main: StreamSide::new(main, settings.queue_plan),
            secondary: StreamSide::new(secondary, settings.queue_plan),
            settings,
            wanted: Mutex::new(RawSceneSwitch::Off),
            restarter: OnceLock::new(),
        }
    }

    /// Подключает перезапуск потока (после старта движка камеры). Подключение разовое; повтор — не молчим.
    pub fn attach_restarter(&self, restarter: Arc<dyn StreamRestarter>) {
        if self.restarter.set(restarter).is_err() {
            tracing::error!(target: LOG_TARGET, "перезапуск потока уже подключён: повторное подключение отброшено");
        }
    }

    /// Основной поток кадров (клон делит состояние с камерой): по нему считаются потери камеры для рекордера.
    pub fn main_stream_handle(&self) -> RawFrameStream {
        self.main.stream.clone()
    }

    fn side(&self, stream: SceneStream) -> &StreamSide {
        match stream {
            SceneStream::Main => &self.main,
            SceneStream::Secondary => &self.secondary,
        }
    }

    fn scene_wanted(&self) -> bool {
        locked(&self.wanted).is_on()
    }

    /// Ставит перезапуск; сам решает, что делать, если порта нет (камеры в сборке нет).
    fn request_restart(&self) -> RestartRequest {
        match self.restarter.get() {
            Some(restarter) => restarter.request_restart(),
            None => RestartRequest::EngineGone,
        }
    }

    /// Какие потоки сейчас собраны не так, как хочет тумблер.
    fn mismatching_streams(&self, scene_wanted: bool) -> Vec<SceneStream> {
        [SceneStream::Main, SceneStream::Secondary]
            .into_iter()
            .filter(|stream| self.side(*stream).mismatches(scene_wanted))
            .collect()
    }

    /// Ждёт, пока каждый из `streams` вернётся собранным как надо. Сначала поток обязан пропасть или смениться,
    /// поэтому условие — «идёт И собран как надо»: старый, неверный поток под него не подходит.
    fn wait_until_rebuilt(&self, streams: &[SceneStream], scene_wanted: bool) -> bool {
        let wait = Wait::begin_limited(self.settings.rebuild_timeout);
        loop {
            if streams
                .iter()
                .all(|stream| self.side(*stream).matches_running(scene_wanted))
            {
                return true;
            }
            if wait.expired() {
                return false;
            }
            wait.pause(self.settings.rebuild_poll);
        }
    }
}

impl RawSceneStreamPort for SceneStreamControl {
    fn set_wanted(&self, switch: RawSceneSwitch) {
        *locked(&self.wanted) = switch;
        for side in [&self.main, &self.secondary] {
            if switch.is_on() {
                side.want_scene();
            } else {
                side.want_no_scene();
            }
        }
    }

    fn reconcile(&self) -> ReconcileOutcome {
        let scene_wanted = self.scene_wanted();
        let mismatching = self.mismatching_streams(scene_wanted);
        if mismatching.is_empty() {
            return ReconcileOutcome::AlreadyMatches;
        }
        match self.request_restart() {
            RestartRequest::Queued => {
                tracing::info!(target: LOG_TARGET, ?mismatching, scene_wanted, "поток кадров собран не под тумблер RAW Scene: перезапуск");
                ReconcileOutcome::RestartRequested
            }
            refused => {
                tracing::warn!(target: LOG_TARGET, ?refused, "перезапуск потока под тумблер RAW Scene не поставлен");
                ReconcileOutcome::RestartNotPossible(refused)
            }
        }
    }

    fn ensure_matches(&self) -> EnsureOutcome {
        let scene_wanted = self.scene_wanted();
        let mismatching = self.mismatching_streams(scene_wanted);
        if mismatching.is_empty() {
            return EnsureOutcome::AlreadyMatches;
        }
        match self.request_restart() {
            RestartRequest::Queued => {}
            refused => return EnsureOutcome::NotRestarted(refused),
        }
        if self.wait_until_rebuilt(&mismatching, scene_wanted) {
            EnsureOutcome::Rebuilt
        } else {
            tracing::warn!(target: LOG_TARGET, ?mismatching, scene_wanted, "поток кадров не вернулся собранным под тумблер RAW Scene за срок");
            EnsureOutcome::TimedOut
        }
    }
}

impl SceneStreamSource for SceneStreamControl {
    fn availability(&self, stream: SceneStream) -> StreamAvailability {
        self.side(stream).availability()
    }

    fn frame_budget(&self, stream: SceneStream) -> Option<FrameBudget> {
        let passport = self.side(stream).stream.shown_stream_passport()?;
        let bytes_per_frame = match record_bytes_per_frame(&nominal_layout(&passport)) {
            Ok(bytes) => bytes,
            Err(message) => {
                tracing::warn!(target: LOG_TARGET, %message, "размер кадра потока не посчитан: ёмкость сцены неизвестна");
                return None;
            }
        };
        Some(FrameBudget {
            bytes_per_frame,
            frames_per_second: passport.frame_rate.frames_per_second(),
        })
    }

    fn next_frame_sequence(&self, stream: SceneStream) -> Option<FrameSequence> {
        let side = self.side(stream);
        // Потока нет — и номера нет: граница не из чего выбирать.
        side.stream.shown_cpu_read()?;
        Some(side.stream.next_frame_sequence())
    }

    fn take_input(&self, stream: SceneStream) -> Result<StreamInput, StreamHandoverRefusal> {
        let side = self.side(stream);
        let availability = side.availability();
        if availability != StreamAvailability::Ready {
            return Err(StreamHandoverRefusal::NotReady(availability));
        }
        let mut slot = locked(&side.consumer);
        match std::mem::replace(&mut *slot, ConsumerSlot::WithScene) {
            ConsumerSlot::Attached(frames) => Ok(StreamInput {
                stream,
                frames,
                frame_bytes: Box::new(PlatformFrameBytes::new(self.settings.fence_timeout)),
            }),
            previous @ (ConsumerSlot::Detached | ConsumerSlot::WithScene) => {
                *slot = previous;
                Err(StreamHandoverRefusal::NoConsumerAttached)
            }
        }
    }

    fn attach_fresh_consumer(&self, stream: SceneStream) {
        // Страж службы зовёт этот метод ровно по каждому забранному входу; чужое состояние слота не затираем.
        if !self.side(stream).after_scene(|| self.scene_wanted()) {
            tracing::warn!(target: LOG_TARGET, ?stream, "свежий потребитель запрошен, а вход потока сцене не отдавался");
        }
    }
}
