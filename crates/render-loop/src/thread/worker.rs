//! Тело потока рендера: цикл «ящик -> машина состояний -> бэкенд -> кадр».
//!
//! Владение: этот объект единолично владеет бэкендом, часами кадров, приёмником ящика,
//! машиной состояний и surface, ещё не переданной бэкенду. Снаружи видны только
//! [`RenderStatus`] (копия под коротким замком) и почтовый ящик.
//!
//! Гарантия по квитанциям: КАЖДЫЙ `SurfaceDestroyed`, попавший в ящик, заканчивается
//! либо подтверждением (после отпускания окна), либо уничтожением запроса
//! (`DroppedWithoutConfirmation`) — даже при панике бэкенда или остановке потока.

use still_contract::develop::DevelopEvent;
use still_contract::frame_choice::NoFrameReason;

use crate::still::{StillCommand, StillCommandKind, StillCommandOutcome};
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use shell_contract::commands::{FrameRate, ScreenWake, ShellCommands};
use shell_contract::performance_hint::PerformanceHintService;
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceReleaseRequest, SurfaceSize};
use shell_contract::time_source::{SharedTimeSource, SystemTimeSource, TimeSource};

use super::adpf::{AdpfReporter, PresentedFrameWork};
use super::frame_clock::{FrameClock, FrameTick};
use super::present_target::TickPlan;
use super::present_target_stats::PresentTargetTracker;
use super::render_wake::RenderWake;
use super::status::{BackendHealth, FaultInfo, FaultKind, RenderState, RenderStatus};
use crate::backend::{BackendDiagnostics, BackendError, DisplayBackend, DisplayInfo, FrameTiming, PresentOutcome};
use crate::config::RenderLoopConfig;
use crate::mailbox::{InboxEvent, RenderInboxReceiver, StampedEvent};
use crate::pacing::{PacingParams, PacingTracker};
use crate::path_timing::{BackendPathTiming, LoopStage, LoopTiming};
use crate::surface_state::{SurfaceAction, SurfacePhase, SurfaceStateMachine};
use crate::ui_overlay::{UiOverlayCommand, UiOverlayOutcome};
use crate::viewfinder::{HorizonFactsBoard, ViewfinderCommand, ViewfinderCommandOutcome};

mod display_wait;
mod frame_accounting;
mod publication;
mod still_steps;
mod timing;
mod video_probe_commands;
mod video_steps;

const LOG_TARGET: &str = "fasticamera::render";

/// Квитанция вместе с моментом, когда оболочка её отправила.
struct PendingRelease {
    request: SurfaceReleaseRequest,
    enqueued_at: Instant,
}

/// Данные одного события, которые действия могут потребить.
#[derive(Default)]
struct ActionContext {
    /// Новая surface из `SurfaceCreated`, пока она не сохранена в `unattached_surface`.
    incoming_surface: Option<NativeSurface>,
    /// Квитанция из `SurfaceDestroyed`.
    release: Option<PendingRelease>,
}

pub(super) struct RenderWorker<B: DisplayBackend, C: FrameClock> {
    config: RenderLoopConfig,
    backend: B,
    clock: C,
    /// Часы порта: «сейчас» для планирования кадра и шагов видео. Замеры длительности самого потока и
    /// сроки ожидания ОС/GPU идут по настоящим часам.
    time: SharedTimeSource,
    receiver: RenderInboxReceiver,
    machine: SurfaceStateMachine,
    /// Surface, принятая из ящика, но ещё не отданная бэкенду (ждёт размера).
    unattached_surface: Option<NativeSurface>,
    pacing: PacingTracker,
    /// Выбор линии кадра, план позднего захвата и их учёт (сессия 07).
    present_target: PresentTargetTracker,
    /// Отчёты системе о работе кадров (ADPF, P13 сессии 07); сессию создаёт на этом потоке.
    adpf: AdpfReporter,
    status: RenderStatus,
    shared_status: Arc<Mutex<RenderStatus>>,
    /// Узкая доска фактов горизонта для экрана: публикуется вместе со статусом (см. `store_status`).
    horizon_board: HorizonFactsBoard,
    next_frame_index: u64,
    next_diagnostics_at: Instant,
    /// Предыдущий кадр закончился ошибкой: повторы подряд не засоряют лог.
    previous_frame_failed: bool,
    /// Когда поток последний раз САМ запросил пересоздание цепочки (после `NeedsRecreate`).
    /// Нужен для паузы между повторами, пока пересоздание откладывается (нулевой размер окна).
    last_self_requested_recreate: Option<Instant>,
    /// Среди ещё не обработанных событий текущего пакета есть `SurfaceDestroyed`. Тогда долгие
    /// ожидания GPU для уходящей surface (пересоздание цепочки) бессмысленны: они съедают бюджет
    /// квитанции оболочки, а `detach` всё равно уничтожит цепочку.
    destroy_queued_in_batch: bool,
    /// Замеры круга потока и номер окна замера (измеритель видеопути, сессия video 11a).
    loop_timing: LoopTiming,
    /// Часть измерителя на стороне бэкенда из последней диагностики (между опросами — прежняя).
    backend_path_timing: BackendPathTiming,
    /// Пульт пробуждения потока: приход кадров камеры у владельца очереди и ящик будят поток без тика экрана.
    render_wake: RenderWake,
    /// Когда статус нужно опубликовать, даже если событий и кадров экрана не было (пробуждения видеопути идут чаще
    /// кадров экрана, а копия статуса под замком — не бесплатна).
    next_idle_publish_at: Instant,
}

/// Что делать после одной итерации цикла.
enum LoopStep {
    Continue,
    Stop,
}

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    #[expect(
        clippy::too_many_arguments,
        reason = "части потока приходят из `RenderLoopParts` по одной"
    )]
    pub(super) fn new(
        config: RenderLoopConfig,
        backend: B,
        clock: C,
        time: SharedTimeSource,
        receiver: RenderInboxReceiver,
        shared_status: Arc<Mutex<RenderStatus>>,
        horizon_board: HorizonFactsBoard,
        performance_hints: Arc<dyn PerformanceHintService>,
    ) -> Self {
        let pacing = PacingTracker::new(PacingParams::from_config(&config));
        let status = RenderStatus::initial(config.expected_refresh_period());
        // Задуманные линии ждут записей о показе столько же, сколько статус хранит сами записи.
        let present_target = PresentTargetTracker::new(&config.present_target, config.recent_presentations_capacity);
        let adpf = AdpfReporter::new(config.adpf.clone(), performance_hints)
            .with_video_step_hint(config.video_path_ab.performance_hint);
        // Пульт будит и ящик (поток без показа спит на нём), и часы кадров, если они поддерживают пробуждение.
        let mut wake_targets = vec![receiver.wake_target()];
        wake_targets.extend(clock.wake_target());
        let render_wake = RenderWake::new(wake_targets);
        Self {
            config,
            backend,
            clock,
            time,
            receiver,
            machine: SurfaceStateMachine::new(),
            unattached_surface: None,
            pacing,
            present_target,
            adpf,
            status,
            shared_status,
            horizon_board,
            next_frame_index: 0,
            next_diagnostics_at: Instant::now(),
            previous_frame_failed: false,
            last_self_requested_recreate: None,
            destroy_queued_in_batch: false,
            loop_timing: LoopTiming::default(),
            backend_path_timing: BackendPathTiming::default(),
            render_wake,
            next_idle_publish_at: Instant::now(),
        }
    }

    /// Точка входа потока. Возвращается только после остановки.
    ///
    /// Каждая итерация цикла идёт под перехватом паники: паника вне вызова бэкенда (часы
    /// кадров, пейсинг, машина состояний, команды оболочки) не должна убить поток молча, оставив
    /// в статусе `Presenting`, а экран навсегда включённым. Она переводит поток в `Faulted`
    /// (причина `WorkerPanic`), снимает блокировку гашения экрана и дальше поток продолжает
    /// только подтверждать квитанции освобождения, пока его не остановят.
    pub(super) fn run(mut self, commands: &dyn ShellCommands) {
        // Часы бэкенду — раньше всего остального: всё, что он создаст дальше, ставит сроки по ним.
        let time = Arc::clone(&self.time);
        self.guarded(|backend| backend.attach_time(time));
        let wake = self.render_wake.clone();
        self.guarded(|backend| backend.attach_render_wake(wake));
        self.request_preferred_frame_rate(commands);
        self.publish();
        loop {
            match catch_unwind(AssertUnwindSafe(|| self.run_iteration(commands))) {
                Ok(LoopStep::Continue) => {}
                Ok(LoopStep::Stop) => break,
                Err(payload) => self.fault_after_loop_panic(payload.as_ref(), commands),
            }
        }
        self.shutdown(commands);
    }

    /// Одна итерация: забрать ящик, обработать события, нарисовать кадр, опубликовать статус.
    fn run_iteration(&mut self, commands: &dyn ShellCommands) -> LoopStep {
        // Во время показа только заглядываем в ящик. Без показа спим на нём: без срока, если снимков нет, и не дольше
        // шага снимков, если они ждут итога (решение 150, `still_steps`).
        let batch = if self.machine.should_present() {
            self.receiver.take_pending()
        } else {
            let limit = self.wait_limit_without_presentation();
            let waiting_since = Instant::now();
            let batch = self.receiver.wait_for_events(limit);
            self.loop_timing
                .record_since(LoopStage::IdleWaitWithoutDisplay, waiting_since);
            batch
        };
        // Сон на ящике в итерацию не входит: измеряется работа потока, а не простой.
        let iteration_started = Instant::now();
        let had_events = !batch.events.is_empty();
        // Для каждого события знаем, лежит ли после него в пакете уничтожение surface.
        let destroy_after: Vec<bool> = destroy_follows_flags(&batch.events);
        for (stamped, destroy_follows) in batch.events.into_iter().zip(destroy_after) {
            self.destroy_queued_in_batch = destroy_follows;
            self.handle_event(stamped);
        }
        self.destroy_queued_in_batch = false;
        self.loop_timing
            .record_since(LoopStage::EventHandling, iteration_started);
        if batch.stop_requested {
            return LoopStep::Stop;
        }
        // Пульт будит поток по приходу кадров только при взведённом видеопути (решение принимают события выше).
        let workload = self.armed_video_workload();
        self.render_wake.note_video_workload(workload);
        self.adpf.video_workload_changed(workload);
        let frame_rendered = if self.machine.should_present() {
            // Видео обрабатывается на каждом пробуждении внутри ожидания тика; кадр экрана идёт по тику.
            self.present_next_frame(workload) == display_wait::DisplayWait::FrameRendered
        } else {
            // Показа нет (пауза Activity при живой surface), но взведённая запись обязана продолжать получать кадры.
            self.drive_video_steps(workload, LoopStage::VideoStepsWithoutDisplay);
            self.advance_stills_without_presentation();
            false
        };
        // Публикация — по делу: события, кадр экрана или срок. Пробуждения видеопути (кадр камеры, опрос GPU)
        // идут чаще и статус не меняют.
        if had_events || frame_rendered || Instant::now() >= self.next_idle_publish_at {
            self.publish_now();
        }
        self.sync_screen_wake(commands);
        let iteration_total = iteration_started.elapsed();
        self.loop_timing.record(LoopStage::Iteration, iteration_total);
        self.loop_timing.note_iteration(iteration_total);
        LoopStep::Continue
    }

    /// Публикует статус сейчас (с замером) и отодвигает срок следующей публикации «по сроку».
    fn publish_now(&mut self) {
        let publish_started = Instant::now();
        self.publish();
        self.loop_timing.record_since(LoopStage::Publish, publish_started);
        self.next_idle_publish_at = Instant::now() + self.config.diagnostics_poll_interval();
    }

    /// Паника в цикле: поток неисправен, но статус честный, экран отпущен, квитанции живы.
    fn fault_after_loop_panic(&mut self, payload: &(dyn Any + Send), commands: &dyn ShellCommands) {
        self.destroy_queued_in_batch = false;
        self.enter_fault(FaultKind::WorkerPanic, panic_message(payload));
        self.publish();
        // Команда оболочки сама могла быть причиной паники: пробуем ещё раз, но не падаем.
        if catch_unwind(AssertUnwindSafe(|| self.sync_screen_wake(commands))).is_err() {
            tracing::error!(target: LOG_TARGET, "снять блокировку гашения экрана после неисправности не удалось");
        }
    }

    /// Ждёт ли уничтожение surface: в пакете после текущего события или уже в ящике. Если да,
    /// долгие ожидания GPU начинать нельзя — иначе они сложатся с `detach` и выйдут за бюджет
    /// квитанции (`release_receipt_budget_ms`). Пропущенное ожидание безопасно: цепочка
    /// всё равно будет уничтожена в `detach`.
    fn teardown_is_imminent(&self) -> bool {
        self.destroy_queued_in_batch || self.receiver.has_pending_surface_destroyed()
    }

    /// Приводит блокировку гашения экрана в соответствие с состоянием показа. Команда
    /// уходит ТОЛЬКО при смене желаемого режима (начали / закончили показ: detach, пауза,
    /// неисправность, остановка), а не на каждом кадре. Вызывается после `publish`, поэтому
    /// `status.state` уже актуален. Итог команды (в том числе отказ) виден в статусе; при
    /// отказе повторов нет, чтобы не засорять очередь команд оболочки.
    fn sync_screen_wake(&mut self, commands: &dyn ShellCommands) {
        if !self.config.keep_screen_on_while_presenting {
            return;
        }
        let wanted = if self.status.state == RenderState::Presenting {
            ScreenWake::KeepOn
        } else {
            ScreenWake::AllowSleep
        };
        if wanted == self.status.screen_wake.requested {
            return;
        }
        let outcome = commands.keep_screen_on(wanted);
        tracing::info!(target: LOG_TARGET, ?wanted, ?outcome, "изменён режим блокировки гашения экрана");
        self.status.screen_wake.requested = wanted;
        self.status.screen_wake.last_outcome = Some(outcome);
        self.status.screen_wake.commands_sent += 1;
        self.store_status();
    }

    fn request_preferred_frame_rate(&mut self, commands: &dyn ShellCommands) {
        match FrameRate::new(self.config.preferred_frame_rate_hz) {
            Ok(rate) => {
                // Без surface платформа лишь запоминает пожелание, оболочка применит его
                // к следующей surface сама — повторять запрос не нужно.
                let outcome = commands.set_preferred_frame_rate(rate);
                tracing::info!(target: LOG_TARGET, ?outcome, hertz = rate.hertz(), "запрошена частота кадров");
                self.status.frame_rate_request = Some(outcome);
            }
            // validate() это исключает; но молча не игнорируем.
            Err(error) => tracing::error!(target: LOG_TARGET, %error, "частота кадров из конфига неверна"),
        }
    }

    // ---- события ящика ----

    fn handle_event(&mut self, stamped: StampedEvent) {
        let StampedEvent { event, enqueued_at } = stamped;
        let mut context = ActionContext::default();
        let actions = match event {
            InboxEvent::SurfaceCreated(surface) => {
                let actions = self.machine.on_created(surface.generation());
                context.incoming_surface = Some(surface);
                actions
            }
            InboxEvent::SurfaceChanged { generation, size } => self.machine.on_changed(generation, size),
            InboxEvent::SurfaceDestroyed(request) => {
                let actions = self.machine.on_destroyed(request.generation());
                context.release = Some(PendingRelease { request, enqueued_at });
                actions
            }
            InboxEvent::Paused => {
                self.machine.on_paused();
                Vec::new()
            }
            InboxEvent::Resumed => {
                self.machine.on_resumed();
                // Что на экране после паузы, неизвестно: бэкенд с пропуском тиков забывает показанный кадр.
                self.guarded(DisplayBackend::presentation_resumed);
                Vec::new()
            }
            InboxEvent::Viewfinder(command) => {
                self.apply_viewfinder_command(command);
                Vec::new()
            }
            InboxEvent::PresentTarget(command) => {
                // Политика линии кадра — состояние потока (не бэкенда): применяется сразу, между кадрами.
                let outcome = self.present_target.apply_command(command);
                self.status.present_target_commands.note(command, outcome);
                self.status.present_target = self.present_target.snapshot();
                Vec::new()
            }
            InboxEvent::Adpf(command) => {
                self.apply_adpf_command(command);
                Vec::new()
            }
            InboxEvent::UiOverlay(command) => {
                self.apply_ui_overlay_command(command);
                Vec::new()
            }
            InboxEvent::Still(command) => {
                self.apply_still_command(*command);
                Vec::new()
            }
            InboxEvent::Timing(command) => {
                self.apply_timing_command(command);
                Vec::new()
            }
            InboxEvent::VideoProbe(command) => {
                self.handle_video_probe_command(command);
                Vec::new()
            }
        };
        self.execute_actions(actions, &mut context);
        // Новая surface принята машиной (её не отвергли): ждёт размера.
        if let Some(surface) = context.incoming_surface.take() {
            self.unattached_surface = Some(surface);
        }
        // Запрос, не использованный действиями, не должен остаться висеть: уничтожение
        // квитанции сообщает оболочке `DroppedWithoutConfirmation`. Для destroyed машина
        // всегда выдаёт ConfirmRelease, так что сюда попадать нечему — это страховка.
        drop(context.release.take());
    }

    /// Команда видоискателю: бэкенд применяет её между кадрами, итог — в статусе. Неисправный
    /// бэкенд не вызывается: команда учитывается как неисполнимая.
    fn apply_viewfinder_command(&mut self, command: ViewfinderCommand) {
        let outcome = self
            .guarded(|backend| backend.apply_viewfinder_command(command.clone()))
            .unwrap_or(ViewfinderCommandOutcome::Unsupported);
        self.status.viewfinder_commands.note(command, outcome);
    }

    /// Команда снимка: бэкенд принимает её между кадрами. Если бэкенд снимков не умеет, поток сам
    /// завершает снимок честным `NotSecured` (инвариант модуля `still`: у каждого `Begin` — ровно один итог),
    /// а чужую цель кодера уничтожает (поверхность отпускается).
    fn apply_still_command(&mut self, command: StillCommand) {
        let kind = StillCommandKind::of(&command);
        match self.guarded(|backend| backend.apply_still_command(command)) {
            Some(StillCommandOutcome::Accepted) => match kind {
                StillCommandKind::Begin => self.status.still_commands.begins_accepted += 1,
                StillCommandKind::Target => self.status.still_commands.targets_accepted += 1,
                StillCommandKind::FlashFailed => self.status.still_commands.flash_failures_accepted += 1,
            },
            Some(StillCommandOutcome::Unsupported(returned)) => match *returned {
                StillCommand::Begin(begin) => {
                    self.status.still_commands.begins_unsupported += 1;
                    tracing::warn!(target: LOG_TARGET, id = begin.plan.id.0, "снимок не поддержан бэкендом: кадра нет");
                    begin.events.deliver(DevelopEvent::NotSecured {
                        id: begin.plan.id,
                        reason: NoFrameReason::NoLiveCameraFrame,
                    });
                }
                // Бэкенд снимков не умеет: о неснятой вспышке сообщать некому, итог снимка уже дан потоком (`Begin`).
                StillCommand::FlashFailed { id, failure } => {
                    self.status.still_commands.flash_failures_dropped += 1;
                    tracing::warn!(target: LOG_TARGET, id = id.0, ?failure, "отказ вспышки без снимка: отброшен");
                }
                StillCommand::Target(offer) => {
                    self.status.still_commands.targets_dropped += 1;
                    tracing::warn!(target: LOG_TARGET, id = offer.id().0, "цель кодера без снимка: отпущена");
                }
            },
            // Бэкенд неисправен (паника внутри guarded): команда потеряна; итог снимка доведёт срок записи.
            None => self.status.still_commands.lost_to_backend_fault += 1,
        }
    }

    /// Команда UI-проходу: бэкенд применяет её между кадрами; итог — в диагностике UI
    /// (`ViewfinderDiagnostics::ui_overlay`). `Unsupported` (бэкенда с видоискателем нет или он неисправен)
    /// не молчит: предупреждение в журнал, источник уничтожен.
    fn apply_ui_overlay_command(&mut self, command: UiOverlayCommand) {
        let outcome = self
            .guarded(|backend| backend.apply_ui_overlay_command(command))
            .unwrap_or(UiOverlayOutcome::Unsupported);
        if outcome == UiOverlayOutcome::Unsupported {
            tracing::warn!(target: LOG_TARGET, "команда UI-проходу не поддержана: видоискателя камеры нет");
        }
    }

    fn execute_actions(&mut self, actions: Vec<SurfaceAction>, context: &mut ActionContext) {
        for action in actions {
            self.execute_action(action, context);
        }
    }

    fn execute_action(&mut self, action: SurfaceAction, context: &mut ActionContext) {
        match action {
            SurfaceAction::Attach { generation, size } => self.attach_surface(generation, size),
            SurfaceAction::Resize { size, .. } => {
                // Смена размера пришла от оболочки: это новая информация, пауза между повторами не нужна.
                self.last_self_requested_recreate = None;
                self.resize_surface(size);
            }
            SurfaceAction::Detach { generation } => self.detach_surface(generation),
            SurfaceAction::DiscardUnattached { generation } => {
                tracing::debug!(target: LOG_TARGET, generation = generation.value(), "surface без размера отброшена");
                self.unattached_surface = None;
            }
            SurfaceAction::RejectIncoming { generation } => {
                tracing::warn!(target: LOG_TARGET, generation = generation.value(), "входящая surface отвергнута");
                context.incoming_surface = None;
            }
            SurfaceAction::ConfirmRelease { generation } => self.confirm_release(generation, context),
        }
    }

    fn attach_surface(&mut self, generation: SurfaceGeneration, size: SurfaceSize) {
        let Some(surface) = self.unattached_surface.take() else {
            // Машина считает, что surface ждёт размера, а её нет: нарушение инварианта.
            self.record_backend_error("attach", "surface для присоединения отсутствует".to_owned());
            self.machine.on_attach_failed(generation);
            return;
        };
        match self.guarded(|backend| backend.attach(surface, size)) {
            Some(Ok(())) => {
                self.pacing.mark_discontinuity();
                self.machine.on_attach_succeeded(generation, size);
                self.status.surfaces_attached += 1;
                tracing::info!(target: LOG_TARGET, generation = generation.value(), ?size, "surface присоединена");
            }
            Some(Err(error)) => {
                self.machine.on_attach_failed(generation);
                self.record_backend_error("attach", error.to_string());
            }
            // Бэкенд недоступен (паника): surface уже поглощена вызовом и уничтожена.
            None => {}
        }
    }

    fn resize_surface(&mut self, size: SurfaceSize) {
        if self.teardown_is_imminent() {
            tracing::debug!(target: LOG_TARGET, "пересоздание цепочки пропущено: surface уже уничтожается");
            return;
        }
        // Записи показов старой цепочки исчезнут вместе с ней: забираем их до пересоздания.
        self.drain_past_presentations();
        match self.guarded(|backend| backend.resize(size)) {
            Some(Ok(())) => {
                self.status.recreations += 1;
                // Номера показов новой цепочки не продолжают старые.
                self.pacing.mark_discontinuity();
            }
            Some(Err(error)) => {
                self.record_backend_error("resize", error.to_string());
                self.handle_surface_lost();
            }
            None => {}
        }
    }

    fn detach_surface(&mut self, generation: SurfaceGeneration) {
        // Последние записи показов забираем, пока цепочка жива: после detach их уже не будет.
        self.drain_past_presentations();
        // Возвращённая surface уничтожается на выходе из блока: окно отпущено ДО подтверждения.
        if let Some(Some(surface)) = self.guarded(DisplayBackend::detach) {
            drop(surface);
        }
        tracing::info!(target: LOG_TARGET, generation = generation.value(), "surface отсоединена");
        // После отсоединения снимаем счётчики: по ним видно, что GPU-объекты освобождены.
        let failures_before = self.status.backend.detach_failures;
        self.poll_diagnostics();
        self.report_new_detach_failures(failures_before);
    }

    fn confirm_release(&mut self, generation: SurfaceGeneration, context: &mut ActionContext) {
        let Some(pending) = context.release.take() else {
            tracing::error!(target: LOG_TARGET, generation = generation.value(), "подтверждать нечего");
            return;
        };
        let release_latency = pending.enqueued_at.elapsed();
        self.status.releases_confirmed += 1;
        self.status.last_release_latency = Some(release_latency);
        // Инвариант: статус публикуется ДО квитанции. Кого разбудит квитанция, тот уже видит
        // итог detach (`detach_failures`, живые объекты) и само подтверждение. Иначе статус
        // обновился бы только в конце итерации — после остальных событий пакета (например,
        // attach новой surface), и проснувшийся читал бы старые счётчики.
        self.publish();
        pending.request.confirm_released();
        tracing::info!(
            target: LOG_TARGET,
            generation = generation.value(),
            latency_us = release_latency.as_micros(),
            "освобождение surface подтверждено"
        );
    }

    // ---- кадры ----

    fn render_frame(&mut self, tick: FrameTick) {
        // acquire ждёт GPU до `acquire_timeout`; при лежащем в ящике уничтожении это ожидание
        // отдало бы бюджет квитанции. Кадр пропускаем: цикл сразу вернётся к ящику.
        if self.teardown_is_imminent() {
            return;
        }
        // Начало периода работы кадра для ADPF (часы не прочитались — кадр без отчёта). Это замер работы для
        // системы, поэтому часы настоящие, а не порт.
        let frame_started = SystemTimeSource.monotonic().ok();
        let target = match self.plan_present_target(self.next_frame_index, &tick) {
            TickPlan::Present { target, .. } => target,
            // Сход на ближнюю линию (решение 54): на этом тике не рисуем, не показываем и камеру не
            // опрашиваем — кадр камеры останется в буфере видоискателя до следующего тика.
            TickPlan::SkipForDepthReduction => return,
        };
        let timing = FrameTiming {
            frame_index: self.next_frame_index,
            vsync_sequence: tick.sequence,
            skipped_vsyncs: tick.skipped_ticks,
            target,
        };
        self.next_frame_index += 1;
        let Some(outcome) = self.guarded(|backend| backend.render_and_present(timing)) else {
            return;
        };
        // Снимки продвигаются ПОСЛЕ показа кадра видоискателя: их полосы GPU встают в очередь за кадром,
        // а не перед ним (сессия 14: видоискатель не ждёт снимка).
        let stills_started = Instant::now();
        self.guarded(DisplayBackend::advance_stills);
        self.loop_timing.record_since(LoopStage::AdvanceStills, stills_started);
        let frame_finished = SystemTimeSource.monotonic().ok();
        let cpu_timing = self.account_frame_cpu_timing();
        let frame_failed = matches!(outcome, PresentOutcome::Failed(_));
        match outcome {
            PresentOutcome::Presented => {
                self.status.frames_presented += 1;
                self.present_target.record_presented(timing.frame_index, &timing.target);
                self.pacing.note_presented_frame(timing.frame_index);
                let work =
                    PresentedFrameWork::measure(timing.frame_index, frame_started, frame_finished, cpu_timing.as_ref());
                if let Some(work) = work {
                    self.adpf.frame_presented(work, self.pacing.refresh_period());
                }
            }
            // Решение 214: картинка не изменилась, кадр не записан и не показан; учёт — в `frame_accounting`.
            PresentOutcome::SkippedUnchanged => self.account_unchanged_skip(),
            // Замер A/B: экран не рисовался нарочно; для пейсинга это задуманный пропуск, но не «ничего не изменилось».
            PresentOutcome::DisplaySuppressed => self.pacing.note_skipped_tick(),
            PresentOutcome::NeedsRecreate => self.recreate_swapchain(),
            PresentOutcome::SurfaceLost => self.handle_surface_lost(),
            PresentOutcome::TimedOut => self.status.acquire_timeouts += 1,
            PresentOutcome::Failed(error) => self.record_frame_failure(&error),
        }
        self.previous_frame_failed = frame_failed;
        // После учёта показа: время GPU может прийти и для кадра, показанного только что.
        self.account_frame_gpu_timings();
        // Каждый кадр, а не по таймеру: драйвер хранит лишь короткую историю времён показа,
        // и при редком опросе записи теряются (это давало ложные «пропуски» в пейсинге).
        self.drain_past_presentations();
        self.poll_diagnostics_if_due();
    }

    /// Пересоздание по запросу бэкенда (`NeedsRecreate`). Повторы реже `recreate_retry_interval`
    /// не выполняются: пока размер окна нулевой, бэкенд откладывает пересоздание и просит его
    /// снова на каждом тике, а каждая попытка — вызовы драйвера и ожидание GPU.
    fn recreate_swapchain(&mut self) {
        let SurfacePhase::Attached { size, .. } = self.machine.phase() else {
            return;
        };
        let now = Instant::now();
        let retry_interval = self.config.recreate_retry_interval();
        if let Some(previous) = self.last_self_requested_recreate
            && now.saturating_duration_since(previous) < retry_interval
        {
            return;
        }
        self.last_self_requested_recreate = Some(now);
        self.resize_surface(size);
    }

    fn handle_surface_lost(&mut self) {
        self.guarded(DisplayBackend::note_surface_lost);
        let actions = self.machine.on_surface_lost();
        self.execute_actions(actions, &mut ActionContext::default());
    }

    fn record_frame_failure(&mut self, error: &BackendError) {
        self.status.backend_errors += 1;
        self.status.last_backend_error = Some(error.to_string());
        if !self.previous_frame_failed {
            tracing::warn!(target: LOG_TARGET, %error, "кадр не показан");
        }
    }

    fn record_backend_error(&mut self, operation: &str, reason: String) {
        tracing::error!(target: LOG_TARGET, operation, %reason, "ошибка бэкенда");
        self.status.backend_errors += 1;
        self.status.last_backend_error = Some(format!("{operation}: {reason}"));
    }

    // ---- диагностика ----

    fn poll_diagnostics_if_due(&mut self) {
        if Instant::now() >= self.next_diagnostics_at {
            self.poll_diagnostics();
        }
    }

    fn poll_diagnostics(&mut self) {
        self.next_diagnostics_at = Instant::now() + self.config.diagnostics_poll_interval();
        let Some(diagnostics) = self.guarded(DisplayBackend::diagnostics) else {
            return;
        };
        // Период экрана спрашиваем у бэкенда на каждом опросе: режим дисплея меняется на ходу
        // (OxygenOS поднимает 60 -> 120 Гц после первого касания).
        self.adopt_reported_refresh_cycle(diagnostics.display.as_ref());
        self.status.pacing = self.pacing.snapshot();
        self.status.present_target = self.present_target.snapshot();
        self.status.adpf = self.adpf.snapshot();
        self.status.display = diagnostics.display.clone();
        self.adopt_backend_health(&diagnostics);
    }

    /// Переносит счётчики бэкенда (объекты GPU, validation, неудачные detach) в статус.
    fn adopt_backend_health(&mut self, diagnostics: &BackendDiagnostics) {
        self.status.backend = BackendHealth::from_diagnostics(diagnostics);
        self.adopt_backend_path_timing(diagnostics.video_path_timing);
    }

    /// Громко сообщает о новых неудачных detach: окно уже возвращено и квитанция подтверждается
    /// (оболочка не должна зависнуть), но Vulkan-объекты утекли, и это не должно быть тихим.
    fn report_new_detach_failures(&self, failures_before: u64) {
        let failures_now = self.status.backend.detach_failures;
        if failures_now > failures_before {
            tracing::error!(
                target: LOG_TARGET,
                detach_failures = failures_now,
                "detach не освободил GPU-объекты: ANativeWindow возвращён и квитанция подтверждена, но VkSurfaceKHR/swapchain утекли и могут удерживать подключение производителя к окну"
            );
        }
    }

    /// Пейсинг судит по РЕАЛЬНОМУ периоду экрана, если бэкенд его знает: система может
    /// держать 90 Гц, хотя просили 120, и тогда сравнение с 120 Гц дало бы ложные пропуски.
    /// Пока период неизвестен (или цепочки нет, как после `detach`), остаётся последнее
    /// известное значение: изначально это запасной период из `preferred_frame_rate_hz`.
    fn adopt_reported_refresh_cycle(&mut self, display: Option<&DisplayInfo>) {
        let Some(period) = display.and_then(|info| info.refresh_cycle) else {
            return;
        };
        // Дрожание измерения (единицы мкс) период не меняет: смена логируется только настоящая.
        if self.pacing.set_refresh_period(period) {
            tracing::info!(target: LOG_TARGET, period_us = period.as_micros(), "пейсинг переключён на реальный период экрана");
        }
        // Отчёт — по периоду, который реально судит пейсинг (а не по последнему шумному замеру).
        self.status.pacing_refresh_period = self.pacing.refresh_period();
    }

    // ---- неисправность и остановка ----

    /// Вызывает бэкенд, перехватывая панику. `None` — бэкенд недоступен: он уже неисправен
    /// или упал прямо сейчас (тогда поток переходит в Faulted).
    fn guarded<T>(&mut self, call: impl FnOnce(&mut B) -> T) -> Option<T> {
        if self.status.fault.is_some() {
            return None;
        }
        match catch_unwind(AssertUnwindSafe(|| call(&mut self.backend))) {
            Ok(value) => Some(value),
            Err(payload) => {
                self.enter_fault(FaultKind::BackendPanic, panic_message(payload.as_ref()));
                None
            }
        }
    }

    /// Переводит поток в неисправное состояние: бэкенд больше не вызывается как исправный,
    /// но запросы освобождения по-прежнему подтверждаются (чтобы оболочка не ждала таймаут).
    fn enter_fault(&mut self, kind: FaultKind, message: String) {
        if self.status.fault.is_some() {
            return;
        }
        tracing::error!(target: LOG_TARGET, ?kind, %message, "поток рендера неисправен");
        self.status.fault = Some(FaultInfo { kind, message });
        self.machine.on_fault();
        self.unattached_surface = None;
        // Последняя попытка отпустить окно. Бэкенд после паники мог остаться в
        // неконсистентном состоянии, поэтому ещё одна паника здесь допустима и гасится.
        let detach_attempt = catch_unwind(AssertUnwindSafe(|| self.backend.detach()));
        let detach_panicked = detach_attempt.is_err();
        if detach_panicked {
            tracing::error!(target: LOG_TARGET, "detach после неисправности тоже упал");
        }
        self.account_detach_after_fault(detach_panicked);
        // Неисправный поток бэкенд больше не двигает: снимки, пережившие detach (захваченные), получают итог сейчас,
        // а не висят до остановки потока. Ещё одна паника здесь тоже гасится — остаётся запасной итог `Drop`.
        if catch_unwind(AssertUnwindSafe(|| self.backend.abandon_stills())).is_err() {
            tracing::error!(target: LOG_TARGET, "отказ от снимков после неисправности тоже упал");
        }
    }

    /// Учёт detach, выполненного на пути неисправности. Обычный опрос диагностики после
    /// неисправности отключён (`guarded`), поэтому без этого шага неудачный detach (утечка
    /// Vulkan-объектов) остался бы невидимым в статусе.
    fn account_detach_after_fault(&mut self, detach_panicked: bool) {
        let failures_before = self.status.backend.detach_failures;
        match catch_unwind(AssertUnwindSafe(|| self.backend.diagnostics())) {
            Ok(diagnostics) => self.adopt_backend_health(&diagnostics),
            Err(_) => tracing::error!(target: LOG_TARGET, "диагностика бэкенда после неисправности тоже упала"),
        }
        if detach_panicked {
            // Бэкенд не смог сообщить итог сам: упавший detach считается неудачным.
            self.status.backend.detach_failures += 1;
        }
        self.report_new_detach_failures(failures_before);
    }

    /// Завершение: отпускает текущую surface. Оставшиеся в ящике запросы доуничтожит
    /// `Drop` приёмника (они увидят `DroppedWithoutConfirmation`).
    fn shutdown(mut self, commands: &dyn ShellCommands) {
        let leftover = self.receiver.take_pending();
        for stamped in leftover.events {
            self.handle_event(stamped);
        }
        let actions = self.machine.on_shutdown();
        self.execute_actions(actions, &mut ActionContext::default());
        self.unattached_surface = None;
        self.publish_final();
        // Остановка — выход из показа: экран снова можно гасить.
        self.sync_screen_wake(commands);
    }
}

/// Для каждого события пакета: есть ли после него (строго позже) `SurfaceDestroyed`.
fn destroy_follows_flags(events: &[StampedEvent]) -> Vec<bool> {
    let mut flags = vec![false; events.len()];
    let mut destroy_seen_later = false;
    for (index, stamped) in events.iter().enumerate().rev() {
        flags[index] = destroy_seen_later;
        if matches!(stamped.event, InboxEvent::SurfaceDestroyed(_)) {
            destroy_seen_later = true;
        }
    }
    flags
}

/// Достаёт текст из полезной нагрузки паники (`&str` или `String`).
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "паника без текстового сообщения".to_owned()
    }
}
