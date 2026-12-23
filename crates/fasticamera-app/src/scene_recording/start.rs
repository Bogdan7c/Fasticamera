//! Старт сцены: порядок действий и откат (E98, E99, FR85, FR86).
//!
//! # Порядок
//! 1. Проверка готовности потоков → каталог сцены → журнал сцены (наблюдатель: его отказ сцену не останавливает).
//! 2. Белое, части конфигурации, датчики, входы потоков → `prepare` рекордера (ждёт первый кадр от каждого потока).
//! 3. Копия полного ответа ВКЛ, захват звука.
//! 4. Граница: `S` впереди → `propose_gate` → команда рендеру → ответ → `confirm_gate`. «Граница пройдена» и
//!    «придержано слишком много» сдвигают `S` дальше (число попыток и запас — в конфиге).
//!
//! # Откат
//! Любой отказ шагов 2–4 откатывает всё начатое: рендер получает `SceneFinished` (взведённая, но не сработавшая
//! граница отменяется — сброс памяти без сцены недопустим), копия и звук выключены, журнал закрыт, потребители
//! очереди подключены заново, каталог сцены стёрт (в нём нет ни одного кадра сцены).

use std::sync::Arc;

use camera_contract::frame_passport::FrameSequence;
use frame_journal::BeginOutcome;
use frame_journal::record::SceneJournalId;
use raw_series::SeriesOrigin;
use raw_series::scene::SceneStream;
use raw_series_recorder::{
    AudioSender, GateError, PreparedScene, ReferenceTrackRequest, SceneParts, StopReason, StreamInput, prepare,
};
use render_loop::viewfinder::SceneRequestId;
use shell_contract::turns::Wait;

use super::naming::scene_name_at;
use super::ports::{AudioStartOutcome, StreamAvailability};
use super::reference_frames::ReferenceGuard;
use super::refusal::StartRefusal;
use super::render_link::BoundaryAnswer;
use super::resources::SceneResources;
use super::running::RunningScene;
use super::service::SceneDeps;
use super::start_parts::{
    CopyGuard, config_snapshots_with_white, environment_of, journal_start_of, plan_warm_up, recorder_config_for,
};
use super::warm_up::WarmUpPlan;

const LOG_TARGET: &str = "fasticamera::scene_recording";

/// Включать ли вторую камеру (`Dual-Cam`) в сцену.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondCamera {
    Include,
    Skip,
}

/// Что просят начать.
#[derive(Debug, Clone)]
pub struct SceneStartRequest {
    /// Кто запустил: нажатие затвора или сценарий с именем.
    pub origin: SeriesOrigin,
    pub second_camera: SecondCamera,
    /// Снимать ли кадры-эталоны (тумблер «Reference Frames» на момент нажатия).
    pub reference_frames: ReferenceTrackRequest,
}

impl SceneStartRequest {
    fn streams(&self) -> Vec<SceneStream> {
        match self.second_camera {
            SecondCamera::Include => vec![SceneStream::Main, SceneStream::Secondary],
            SecondCamera::Skip => vec![SceneStream::Main],
        }
    }
}

/// Источник номеров запросов границы: каждая попытка получает свой номер, поэтому ответ узнаётся по нему.
#[derive(Debug)]
pub(super) struct RequestIds {
    next: u64,
}

impl RequestIds {
    pub(super) fn new() -> Self {
        Self { next: 1 }
    }

    fn next_id(&mut self) -> SceneRequestId {
        let id = SceneRequestId(self.next);
        self.next += 1;
        id
    }
}

/// Начинает сцену. Успех — идущая сцена; отказ — всё откатано, причина названа.
pub(super) fn begin_scene(
    deps: SceneDeps<'_>,
    requests: &mut RequestIds,
    request: &SceneStartRequest,
) -> Result<RunningScene, StartRefusal> {
    let directory_root = deps.catalog.root().to_path_buf();
    if directory_root.as_os_str().is_empty() {
        return Err(StartRefusal::NoDirectory);
    }
    let streams = request.streams();
    for stream in &streams {
        let availability = deps.platform.streams.availability(*stream);
        if availability != StreamAvailability::Ready {
            return Err(StartRefusal::StreamNotReady {
                stream: *stream,
                availability,
            });
        }
    }
    // Длина разгона считается ДО каталога и журнала: отказ (частота кадров неизвестна) ничего не создаёт.
    let warm_up = plan_warm_up(deps.config, deps.platform)?;
    let started_unix_millis = deps.platform.recorder_ports.date.unix_millis();
    let scene_id = deps
        .catalog
        .unused_scene_id(&scene_name_at(started_unix_millis))
        .map_err(|error| StartRefusal::SceneName(error.to_string()))?;
    // Номер для журнала проверяется ДО создания каталога: негодный номер отказывает старт, а не журнал молча.
    let journal_id =
        SceneJournalId::new(scene_id.as_str()).map_err(|error| StartRefusal::SceneName(error.to_string()))?;
    let active = deps.catalog.open_scene(scene_id)?;
    let resources = SceneResources {
        streams: deps.platform.streams.clone(),
        render: deps.render.clone(),
        journal: deps.journal.clone(),
        active,
        taken_streams: Vec::new(),
        copy: None,
        reference: None,
        audio: None,
        journal_file: None,
    };
    let mut attempt = StartAttempt {
        deps,
        resources,
        warm_up,
        prepared: None,
    };
    match attempt.run(requests, request, &streams, journal_id) {
        Ok(running_request) => Ok(attempt.into_running(running_request)),
        Err(refusal) => {
            attempt.roll_back();
            Err(refusal)
        }
    }
}

/// Начинающаяся сцена: накапливает то, что уже сделано, чтобы откатить ровно это.
struct StartAttempt<'a> {
    deps: SceneDeps<'a>,
    resources: SceneResources,
    /// Вычисленный разгон этой сцены: он же в конфиге рекордера, в журнале и на экране.
    warm_up: WarmUpPlan,
    prepared: Option<PreparedScene>,
}

impl StartAttempt<'_> {
    fn run(
        &mut self,
        requests: &mut RequestIds,
        request: &SceneStartRequest,
        streams: &[SceneStream],
        journal_id: SceneJournalId,
    ) -> Result<SceneRequestId, StartRefusal> {
        self.start_journal(journal_id, request.second_camera);
        let parts = self.build_parts(request, streams)?;
        let prepared = prepare(parts, &self.deps.platform.recorder_ports)?;
        self.prepared = Some(prepared);
        self.resources.copy = Some(CopyGuard::switch_on(self.deps.platform.full_result_copy.clone()));
        self.start_audio();
        // До границы: рендер должен знать о заявке, когда узнает кадр начала сцены.
        self.start_reference_frames();
        self.place_boundary(requests)
    }

    /// Журнал сцены только наблюдает: любой исход, кроме `Started`, — запись в лог, а не отказ старта.
    fn start_journal(&mut self, journal_id: SceneJournalId, second_camera: SecondCamera) {
        let directory = self.resources.active.directory().to_path_buf();
        let config = self.deps.config;
        let journal = self.deps.journal;
        let warm_up = &self.warm_up;
        // Заголовок собирается, только если журнал включён (выключенному не нужны ни аллокации, ни разбор).
        let outcome = journal.begin_scene(|identity| {
            journal_start_of(
                identity,
                journal,
                journal_id,
                &directory,
                config,
                warm_up,
                second_camera,
            )
        });
        if let BeginOutcome::Started { path } = outcome {
            self.resources.journal_file = path.file_name().map(|name| name.to_string_lossy().into_owned());
        }
    }

    fn build_parts(
        &mut self,
        request: &SceneStartRequest,
        streams: &[SceneStream],
    ) -> Result<SceneParts, StartRefusal> {
        let platform = self.deps.platform;
        let white = self.deps.white.current_white().ok_or(StartRefusal::WhiteUnavailable)?;
        let config_snapshots = config_snapshots_with_white(platform.config.snapshots(), &white)?;
        let sensors = platform.sensors.open_feeds()?;
        let mut inputs: Vec<StreamInput> = Vec::with_capacity(streams.len());
        for stream in streams {
            let input = platform
                .streams
                .take_input(*stream)
                .map_err(|reason| StartRefusal::StreamHandover {
                    stream: *stream,
                    reason,
                })?;
            // Забранный потребитель уничтожит рекордер: свежий подключим при любом конце.
            self.resources.taken_streams.push(*stream);
            inputs.push(input);
        }
        let (environment, build_revision) = environment_of(self.deps.journal);
        Ok(SceneParts {
            scene_id: self.resources.active.scene_id().clone(),
            directory: self.resources.active.directory().to_path_buf(),
            origin: request.origin.clone(),
            environment,
            build_revision,
            // Свой экземпляр конфига на сцену: длина разгона вписана вычисленная, а не из конфига приложения.
            config: recorder_config_for(self.deps.config, &self.warm_up),
            streams: inputs,
            sensors,
            config_snapshots,
            journal: self.deps.journal.sink(),
            reference_frames: request.reference_frames,
        })
    }

    /// Эталоны снимает поток рендера, пишет дорожка рекордера. Нет дорожки (тумблер выключен или файлы не
    /// открылись) или рендера эталонов — ничего не открывается.
    fn start_reference_frames(&mut self) {
        let Some(input) = self.prepared_ref().reference_input() else {
            return;
        };
        let Some(exchange) = self.deps.reference_capture else {
            tracing::warn!(target: LOG_TARGET, "эталоны включены, но снимать их в этой сборке нечем");
            return;
        };
        self.resources.reference = Some(ReferenceGuard::open(
            Arc::clone(exchange),
            self.deps.config.recorder.reference_frames,
            input,
        ));
    }

    /// Сырой звук: недоступный микрофон — пометка в самой сцене, а не тишина без пояснения.
    fn start_audio(&mut self) {
        let Some(prepared) = self.prepared.as_mut() else {
            return;
        };
        let Some(sender) = prepared.take_audio_sender() else {
            return;
        };
        match self.deps.platform.audio.start_capture(sender) {
            AudioStartOutcome::Started(capture) => self.resources.audio = Some(capture),
            AudioStartOutcome::Unavailable { message, sender } => {
                note_audio_unavailable(sender, message);
            }
        }
    }

    /// Ставит границу сцены: см. порядок в доке модуля.
    fn place_boundary(&mut self, requests: &mut RequestIds) -> Result<SceneRequestId, StartRefusal> {
        let config = self.deps.config;
        let mut floor: Option<FrameSequence> = None;
        for attempt in 1..=config.boundary_attempts {
            let from = self.choose_boundary(attempt, floor)?;
            let proposed = self.prepared_ref().propose_gate(from);
            match proposed {
                Ok(()) => {}
                Err(GateError::AlreadyPast { last_seen, .. }) => {
                    floor = Some(last_seen);
                    continue;
                }
                Err(other) => return Err(StartRefusal::Gate(other)),
            }
            let request = requests.next_id();
            match self.submit_and_wait(request, from) {
                Ok(BoundaryAnswer::Armed) => match self.prepared_ref().confirm_gate(from) {
                    Ok(()) => return Ok(request),
                    Err(GateError::HoldOverflowed { .. }) => {
                        // Кадров ≥ S пришло больше, чем рекордер может придержать: граница взведена у рендера, но
                        // сцены по ней не будет — отменяем обе стороны и берём границу дальше.
                        self.cancel_boundary(request, from);
                    }
                    Err(other) => {
                        self.cancel_boundary(request, from);
                        return Err(StartRefusal::Gate(other));
                    }
                },
                Ok(BoundaryAnswer::AlreadyPast { last_processed }) => {
                    self.cancel_gate_quietly(from);
                    floor = Some(last_processed);
                }
                Ok(BoundaryAnswer::Refused { why }) => {
                    self.cancel_gate_quietly(from);
                    return Err(StartRefusal::BoundaryRefused { why });
                }
                Err(refusal) => {
                    self.cancel_boundary(request, from);
                    return Err(refusal);
                }
            }
        }
        Err(StartRefusal::BoundaryAttemptsExhausted {
            attempts: config.boundary_attempts,
        })
    }

    /// Номер границы: впереди последнего опубликованного кадра и впереди всего, что рендер уже принял; запас
    /// растёт с номером попытки.
    fn choose_boundary(&self, attempt: u32, floor: Option<FrameSequence>) -> Result<FrameSequence, StartRefusal> {
        let hint = self
            .deps
            .platform
            .streams
            .next_frame_sequence(SceneStream::Main)
            .ok_or(StartRefusal::StreamNotReady {
                stream: SceneStream::Main,
                availability: StreamAvailability::NoStream,
            })?;
        let first_free = floor.map_or(hint.0, |known| hint.0.max(known.0.saturating_add(1)));
        let margin = u64::from(self.deps.config.boundary_margin_frames) * u64::from(attempt);
        Ok(FrameSequence(first_free.saturating_add(margin)))
    }

    /// Отправляет границу рендеру и ждёт ответа до срока.
    fn submit_and_wait(&self, request: SceneRequestId, from: FrameSequence) -> Result<BoundaryAnswer, StartRefusal> {
        let link = &self.resources.render;
        let ticket = link.submit_boundary(request, from)?;
        let timeout = self.deps.config.boundary_answer_timeout();
        let wait = Wait::begin_limited(timeout);
        loop {
            if let Some(answer) = link.boundary_answer(&ticket) {
                return Ok(answer);
            }
            if wait.expired() {
                return Err(StartRefusal::BoundaryNoAnswer {
                    waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                });
            }
            wait.pause(self.deps.config.render_poll_step());
        }
    }

    /// Отменяет границу у обеих сторон: рекордер отпускает придержанное, рендер снимает взведённую границу.
    fn cancel_boundary(&self, request: SceneRequestId, from: FrameSequence) {
        self.cancel_gate_quietly(from);
        if let Err(error) = self.resources.render.submit_finished(request) {
            tracing::warn!(target: LOG_TARGET, %error, "рендер не получил отмену границы сцены");
        }
    }

    fn cancel_gate_quietly(&self, from: FrameSequence) {
        if let Err(error) = self.prepared_ref().cancel_gate(from) {
            tracing::warn!(target: LOG_TARGET, %error, "рекордер не отменил границу сцены");
        }
    }

    fn prepared_ref(&self) -> &PreparedScene {
        // Граница ставится только после `prepare`: отсутствие рекордера здесь — нарушение порядка шагов.
        self.prepared
            .as_ref()
            .unwrap_or_else(|| unreachable!("граница сцены ставится после prepare"))
    }

    /// Откат: обратный порядок всего, что успели сделать.
    fn roll_back(mut self) {
        // Границу рендера отменяет сам шаг границы (`cancel_boundary`) на каждом своём отказе: до отката дело доходит
        // только с уже отменённой границей, повторная отмена была бы шумом.
        if let Some(prepared) = self.prepared.take() {
            // Остановка закрывает потоки и манифест; сцены без кадров из этого не выйдет — каталог ниже стирается.
            match prepared.stop(StopReason::ByUser) {
                Ok(stopped) => drop(stopped),
                Err(error) => tracing::warn!(target: LOG_TARGET, %error, "рекордер не остановился при откате старта"),
            }
        }
        self.resources.release_capture();
        let _ = self.resources.close_journal();
        self.resources.reattach_consumers();
        if let Err(error) = self.resources.active.remove_unstarted_directory() {
            tracing::warn!(target: LOG_TARGET, %error, "каталог несостоявшейся сцены не стёрт");
        }
    }

    fn into_running(self, request: SceneRequestId) -> RunningScene {
        let prepared = self
            .prepared
            .unwrap_or_else(|| unreachable!("успешный старт не бывает без рекордера"));
        let time = Arc::clone(&self.deps.platform.recorder_ports.time);
        RunningScene::new(prepared, self.resources, request, self.warm_up.duration(), time)
    }
}

/// Сообщает в сцену, что микрофон недоступен: пометка «захват не удался» встанет в индекс звука.
fn note_audio_unavailable(mut sender: AudioSender, message: String) {
    tracing::warn!(target: LOG_TARGET, %message, "микрофон недоступен: сцена без звука");
    if sender.capture_failed(message).is_err() {
        tracing::warn!(target: LOG_TARGET, "сцена закрылась раньше, чем записалась пометка о звуке");
    }
}
