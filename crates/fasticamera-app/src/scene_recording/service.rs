//! Служба сцены: единственная точка входа драйвера записи. Владеет идущей сценой, каталогом и кэшем готовности.
//!
//! Драйвер видео знает только намерения этой службы: «готовность», «начать», «опросить», «остановить», «пауза» и
//! «очистить». Как устроены порты платформы, рекордер и связь с рендером, он не видит (правило 3 `AGENTS.md`).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_contract::zoom::StandbyPolicy;
use camera_screen::{RawSceneEndReason, RawSceneFacts, RawSceneReadiness};
use raw_series::scene::SceneStream;
use raw_series_recorder::{PauseError, StopReason};
use render_loop::reference_frames::SharedReferenceExchange;
use shell_contract::clock::BoottimeNanos;
use video_contract::RecordingState;

use super::catalog::{SceneCatalog, SceneCleaner};
use super::closing_report::SceneClosingLog;
use super::config::RawSceneSection;
use super::facts::useful_capacity_us;
use super::ports::{FrameBudget, ScenePlatform, SceneWhiteSource, StreamAvailability};
use super::refusal::StartRefusal;
use super::render_link::SceneRenderLink;
use super::running::{RunningScene, SceneClosure};
use super::start::{RequestIds, SceneStartRequest, begin_scene};
use super::start_parts::{plan_warm_up, recorder_config_for};
use crate::flight_recorder::RecordingJournal;

const LOG_TARGET: &str = "fasticamera::scene_recording";

/// Что приложение собирает при запуске, чтобы сцена могла сниматься: настройки сцены, порты платформы и каталог.
#[derive(Clone)]
pub struct SceneRecordingWiring {
    pub config: RawSceneSection,
    pub platform: ScenePlatform,
    pub catalog: SceneCatalog,
    /// Потоки кадров сцены: взвод видео пересобирает по ним поток под тумблер. `None` — потоков сцены нет (тесты).
    pub stream_port: Option<Arc<dyn crate::scene_platform::RawSceneStreamPort>>,
    /// Обмен с потоком рендера о кадрах-эталонах. `None` — снимать их нечем (тесты без видеокарты).
    pub reference_capture: Option<SharedReferenceExchange>,
    /// Ящик итогов закрытия: служба кладёт, `CameraScreenService` отдаёт сценарию (служба живёт на другом потоке).
    pub closings: SceneClosingLog,
}

impl SceneRecordingWiring {
    /// Подключает обмен с потоком рендера о кадрах-эталонах (FR124): без него тумблер ничего не снимает.
    pub fn with_reference_capture(mut self, exchange: SharedReferenceExchange) -> Self {
        self.reference_capture = Some(exchange);
        self
    }
}

/// Что нужно старту сцены от службы (одним пакетом, чтобы подписи не разрастались).
#[derive(Clone, Copy)]
pub(super) struct SceneDeps<'a> {
    pub(super) config: &'a RawSceneSection,
    pub(super) platform: &'a ScenePlatform,
    pub(super) catalog: &'a SceneCatalog,
    pub(super) render: &'a Arc<dyn SceneRenderLink>,
    pub(super) white: &'a Arc<dyn SceneWhiteSource>,
    pub(super) journal: &'a RecordingJournal,
    pub(super) reference_capture: Option<&'a SharedReferenceExchange>,
}

/// Конец сцены, как его видит драйвер.
#[derive(Debug)]
pub struct SceneEnd {
    pub reason: RawSceneEndReason,
    pub closure: SceneClosure,
}

/// Кэш готовности: места на накопителе не читаем при каждом снимке фактов.
struct ReadinessCache {
    value: RawSceneReadiness,
    taken_at: Instant,
}

/// Служба сцены.
pub struct SceneRecordingService {
    config: RawSceneSection,
    platform: ScenePlatform,
    catalog: SceneCatalog,
    render: Arc<dyn SceneRenderLink>,
    white: Arc<dyn SceneWhiteSource>,
    journal: RecordingJournal,
    reference_capture: Option<SharedReferenceExchange>,
    closings: SceneClosingLog,
    requests: RequestIds,
    running: Option<RunningScene>,
    /// Факты идущей сцены с последнего опроса: чтение фактов не должно менять сцену.
    last_facts: Option<RawSceneFacts>,
    readiness: Option<ReadinessCache>,
}

impl SceneRecordingService {
    /// `render` — граница с рендером, `white` — источник белого (ручка камеры), `journal` — «чёрный ящик» записи.
    pub fn new(
        wiring: SceneRecordingWiring,
        render: Arc<dyn SceneRenderLink>,
        white: Arc<dyn SceneWhiteSource>,
        journal: RecordingJournal,
    ) -> Self {
        Self {
            config: wiring.config,
            platform: wiring.platform,
            catalog: wiring.catalog,
            render,
            white,
            journal,
            reference_capture: wiring.reference_capture,
            closings: wiring.closings,
            requests: RequestIds::new(),
            running: None,
            last_facts: None,
            readiness: None,
        }
    }

    /// Когда во время сцены соседнюю камеру можно держать тёплой.
    pub fn standby_policy(&self) -> StandbyPolicy {
        StandbyPolicy::UpToFrameRate(self.config.warm_neighbour_up_to_fps)
    }

    /// Идёт ли сцена (в том числе на паузе).
    pub fn is_active(&self) -> bool {
        self.running.is_some()
    }

    /// Состояние записи для затвора экрана: как у видео.
    pub fn state(&self) -> RecordingState {
        match &self.running {
            None => RecordingState::Idle,
            Some(running) if running.is_paused() => RecordingState::Paused,
            Some(_) => RecordingState::Recording,
        }
    }

    /// Факты идущей сцены (с последнего опроса); `None` — сцены нет.
    pub fn facts(&self) -> Option<RawSceneFacts> {
        self.running.as_ref().and(self.last_facts)
    }

    /// Сколько записано без пауз, мкс (таймер экрана).
    pub fn elapsed_us(&self, now: Instant) -> u64 {
        self.running.as_ref().map_or(0, |running| {
            u64::try_from(running.elapsed_at(now).as_micros()).unwrap_or(u64::MAX)
        })
    }

    /// Ручка очистки закрытых сцен (для эффекта «Clear Scenes»).
    pub fn cleaner(&self) -> SceneCleaner {
        self.catalog.cleaner()
    }

    /// Готовность кнопки записи: снимет ли она сцену и на сколько секунд хватит места. Идущая сцена остаётся
    /// «взведённой» (договор экрана): ёмкость берётся из последнего подсчёта.
    pub fn readiness(&mut self, now: Instant) -> RawSceneReadiness {
        if self.running.is_some() {
            return self
                .readiness
                .as_ref()
                .map_or(RawSceneReadiness::Armed { useful_capacity_us: 0 }, |cache| cache.value);
        }
        let fresh = self
            .readiness
            .as_ref()
            .filter(|cache| now.saturating_duration_since(cache.taken_at) < self.config.readiness_refresh());
        if let Some(cache) = fresh {
            return cache.value;
        }
        let value = self.compute_readiness();
        self.readiness = Some(ReadinessCache { value, taken_at: now });
        value
    }

    /// Сбрасывает кэш готовности (изменился режим камеры или носитель).
    pub fn invalidate_readiness(&mut self) {
        self.readiness = None;
    }

    fn compute_readiness(&self) -> RawSceneReadiness {
        let streams = &self.platform.streams;
        if streams.availability(SceneStream::Main) != StreamAvailability::Ready {
            return RawSceneReadiness::NotArmed;
        }
        let budgets: Vec<FrameBudget> = [SceneStream::Main, SceneStream::Secondary]
            .into_iter()
            .filter(|stream| streams.availability(*stream) == StreamAvailability::Ready)
            .filter_map(|stream| streams.frame_budget(stream))
            .collect();
        // Ёмкость считается с тем же разгоном, что получит сцена: иначе «RAW · N s» до старта разошлось бы с настоящей.
        let recorder = match plan_warm_up(&self.config, &self.platform) {
            Ok(warm_up) => recorder_config_for(&self.config, &warm_up),
            Err(refusal) => {
                tracing::debug!(target: LOG_TARGET, %refusal, "разгон не вычислен: сцена не взводится");
                return RawSceneReadiness::NotArmed;
            }
        };
        let free_bytes = self.free_bytes_of_scene_root();
        match useful_capacity_us(&recorder, free_bytes, &budgets) {
            Some(useful_capacity_us) => RawSceneReadiness::Armed { useful_capacity_us },
            // Места или скорости не знаем: честнее не обещать сцену, чем показать выдуманную длину.
            None => RawSceneReadiness::NotArmed,
        }
    }

    /// Свободное место там, куда лягут сцены: каталога сцен может ещё не быть — спрашиваем у ближайшего
    /// существующего предка (тот же накопитель).
    fn free_bytes_of_scene_root(&self) -> Option<u64> {
        let existing = nearest_existing_ancestor(self.catalog.root())?;
        match self.platform.recorder_ports.free_space.free_bytes(existing) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "свободное место для сцены не прочитано");
                None
            }
        }
    }

    /// Начинает сцену. Отказ откатывает всё начатое; причина — в `Err`.
    pub fn start(&mut self, request: &SceneStartRequest) -> Result<(), StartRefusal> {
        if self.running.is_some() {
            return Err(StartRefusal::AlreadyRunning);
        }
        let deps = SceneDeps {
            config: &self.config,
            platform: &self.platform,
            catalog: &self.catalog,
            render: &self.render,
            white: &self.white,
            journal: &self.journal,
            reference_capture: self.reference_capture.as_ref(),
        };
        let mut running = begin_scene(deps, &mut self.requests, request)?;
        self.last_facts = Some(running.poll().facts);
        self.running = Some(running);
        Ok(())
    }

    /// Опрос идущей сцены: освежает факты и, если рекордер сам кончил сцену (потеря, предел, накопитель, камера),
    /// закрывает её и возвращает конец.
    pub fn poll(&mut self) -> Option<SceneEnd> {
        let running = self.running.as_mut()?;
        let poll = running.poll();
        self.last_facts = Some(poll.facts);
        if poll.ended_by_recorder.is_some() {
            return self.close(StopReason::ByUser);
        }
        None
    }

    /// Останавливает сцену по причине `reason`. `None` — сцены не было.
    pub fn stop(&mut self, reason: StopReason) -> Option<SceneEnd> {
        self.close(reason)
    }

    fn close(&mut self, reason: StopReason) -> Option<SceneEnd> {
        let running = self.running.take()?;
        self.last_facts = None;
        let closure = running.close(reason);
        self.closings.record(closure.report.clone());
        // Свободного места стало меньше на размер сцены: готовность считается заново.
        self.readiness = None;
        Some(SceneEnd {
            reason: closure.reason,
            closure,
        })
    }

    /// Пауза сцены.
    pub fn pause(&mut self) -> Result<(), PauseError> {
        let at = self.boundary_boottime();
        self.running
            .as_mut()
            .ok_or(PauseError::SceneEnded)
            .and_then(|running| running.pause(at))
    }

    /// Продолжение сцены после паузы.
    pub fn resume(&mut self) -> Result<(), PauseError> {
        let at = self.boundary_boottime();
        self.running
            .as_mut()
            .ok_or(PauseError::SceneEnded)
            .and_then(|running| running.resume(at))
    }

    /// Метка границы паузы на шкале кадров (`BOOTTIME` часов приложения). Отказ чтения не роняет паузу: ноль виден в
    /// сцене как явный сбой, а причина — в логе.
    fn boundary_boottime(&self) -> BoottimeNanos {
        self.platform.recorder_ports.time.boottime().unwrap_or_else(|error| {
            tracing::error!(target: LOG_TARGET, %error, "часы CLOCK_BOOTTIME не прочитаны: граница паузы нулевая");
            BoottimeNanos::from_nanos(0)
        })
    }

    /// Каждые сколько просыпаться во время сцены (тот же ритм, что у записи видео задаёт служба видео).
    pub fn poll_period_hint(&self) -> Duration {
        self.config.render_poll_step()
    }
}

/// Ближайший существующий каталог вверх по пути (сам путь, если он есть).
fn nearest_existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|candidate| candidate.exists())
}
