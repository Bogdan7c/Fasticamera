//! Присоединённый показ: цель `DisplayTarget` + пайплайн тестового паттерна + учёт кадров.
//!
//! Владение и порядок уничтожения (ЗДЕСЬ ЖИВЁТ ЛОВУШКА A3, VUID-vkDestroyPipeline-00765):
//! пайплайн паттерна нельзя уничтожать, пока GPU ещё исполняет кадры, записанные с ним.
//! Кадры в полёте принадлежат `DisplayTarget`, а `detach`/`Drop` цели дожидаются GPU.
//! Поэтому:
//! * цель и паттерн живут в [`DisplayChain`], которая уничтожает их ТОЛЬКО через [`DisplayChain::release`]:
//!   сначала `detach` цели, и лишь после успеха — паттерн;
//! * если `detach` не удался (GPU завис, `gpu-vulkan` намеренно оставил swapchain/кольцо кадров
//!   в утечке), паттерн тоже намеренно утекает: кадры в полёте всё ещё могут ссылаться на пайплайн;
//! * то же правило действует в `Drop` (`AttachedDisplay` уничтожен без `release`);
//! * при смене формата пайплайн пересоздаётся после ожидания собственных сабмитов цели
//!   (не всего устройства).

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::swapchain::{
    AcquireOutcome, DetachError, DisplayTarget, PresentOutcome as GpuPresentOutcome, PresentRequest,
    PresentationSurface, RecreateOutcome, SwapchainError,
};
use gpu_vulkan::test_pattern::TestPattern;
use shell_contract::surface::{NativeSurface, SurfaceSize};
use shell_contract::time_source::SharedTimeSource;

#[cfg(feature = "test-support")]
use super::ViewfinderReadback;
use super::camera::StillFeed;
use super::camera::journal::screen::TickCause;
use super::camera::{
    AcquiredFrame, AutoExposureParts, CameraDrawError, CameraFeed, CameraPipelines, CameraSession, FrameDisposition,
    UiOverlayFrame, UiOverlayState, ViewfinderSettings, ViewfinderStats, WhiteBalanceParts,
};
use super::config::VulkanBackendConfig;
use super::mapping::{FailureKind, classify_swapchain_error, display_info, gpu_backend_error};
use super::present_history::PresentHistory;
use super::present_time::PresentTimePolicy;
use crate::backend::{
    AttachError, BackendError, DisplayInfo, FrameCpuTiming, FrameGpuTiming, FrameLatchPlan, FrameTiming,
    LatchWaitResult, PresentOutcome,
};
use crate::camera_diagnostics::CameraStreamDiagnostics;
use crate::path_timing::PathTimingRecorder;
use crate::viewfinder::{AwbStatisticsFeed, ViewfinderDiagnostics};

mod camera_painter;
mod frame_hold;
mod metered_frame;
#[cfg(feature = "test-support")]
mod scope_readback;
mod screen_journal;
mod screen_present;
mod timing;
mod video_step_works;

use camera_painter::create_camera_painter;
use frame_hold::FrameHold;
use timing::{elapsed_between, read_monotonic_clock};

const LOG_TARGET: &str = "fasticamera::render::vulkan";

/// С какой длительности «захват → сабмит» кадр видоискателя пишется в лог отладки (две длины кадра 60 Гц).
/// Только диагностика (14c): по моментам долгих кадров ищется, с чем они совпадают (работы мастерской
/// снимка и т. п.); на поведение порог не влияет.
const SLOW_FRAME_DEBUG_LOG_THRESHOLD: Duration = Duration::from_micros(33_333);

/// Итог освобождения показа.
#[derive(Debug)]
pub(super) struct ReleaseReport {
    /// Окно платформы, которое можно отпускать (`None` — бэкенд не смог его вернуть).
    pub(super) surface: Option<NativeSurface>,
    /// Ошибка уничтожения цепочки: окно всё равно возвращено, но объекты GPU могли остаться.
    pub(super) error: Option<BackendError>,
    /// Итоговые счётчики показа кадров камеры этой surface (`None` — показывался тестовый паттерн).
    pub(super) camera: Option<CameraStreamDiagnostics>,
    /// Статистика видоискателя, которую сессия возвращает владельцу (`None` — камеры не было).
    pub(super) viewfinder: Option<ViewfinderStats>,
}

/// Что нужно показу камеры при присоединении surface.
pub(super) struct CameraAttach<'a> {
    /// Источник кадров и фабрика импортёра.
    pub(super) feed: &'a CameraFeed,
    /// Действующие настройки видоискателя.
    pub(super) settings: ViewfinderSettings,
    /// Статистика видоискателя: забирается сессией и возвращается при освобождении (или при отказе).
    pub(super) stats: &'a mut Option<ViewfinderStats>,
    /// Измеритель видеопути бэкенда (клон достаётся владельцам шагов видео, кодера и кадра экрана).
    pub(super) path_timing: &'a std::sync::Arc<crate::path_timing::PathTimingRecorder>,
    /// Окно статистики времени GPU (если статистики ещё нет).
    pub(super) gpu_time_window_frames: usize,
    /// Лента статистики AWB.
    pub(super) awb_feed: &'a AwbStatisticsFeed,
    /// Белая видоискателя: настройки и ящик указаний владельца белого.
    pub(super) white_balance: WhiteBalanceParts,
    /// Наш AE: настройки и ящики движка (`None` — вендорский AE, подтяжки и предложений нет).
    pub(super) auto_exposure: Option<AutoExposureParts>,
    /// Профили шумодава, шума и движения + источник гироскопа (сессия 09).
    pub(super) denoise_runtime: super::camera::ViewfinderDenoiseRuntime,
    /// Отложенная причина сброса памяти шумодава (до появления первой surface/цепочки показа).
    pub(super) initial_denoise_reset: Option<denoise_model::MemoryResetCause>,
}

/// Чем рисуется содержимое кадра. Пайплайн всегда записан в кадры цели, поэтому уничтожается только
/// после того, как цель освободила GPU (см. [`DisplayChain::release`]).
enum Painter {
    /// Тестовый паттерн (градиент + метка кадра).
    TestPattern(TestPattern),
    /// Кадры камеры: объекты GPU (ISP, компоновщик, мозаика) и состояние показа (лизинги, серии сабмитов).
    Camera {
        pipelines: Box<CameraPipelines>,
        session: Box<CameraSession>,
    },
}

/// Цель показа вместе с рисовальщиком, записанным в её кадры. Единственный способ их уничтожить —
/// [`DisplayChain::release`]: он знает, что пайплайн нельзя трогать, пока цель не освободила GPU.
struct DisplayChain {
    target: DisplayTarget,
    painter: Painter,
}

/// Чем закончилось освобождение цепочки.
struct ChainRelease {
    /// Поверхность, возвращённая целью (при ошибке detach — тоже).
    surface: PresentationSurface,
    /// Ошибка `detach` цели, если GPU не освободился.
    detach_error: Option<GpuError>,
    /// Итоговые счётчики показа камеры.
    camera: Option<CameraStreamDiagnostics>,
    /// Статистика видоискателя для владельца.
    viewfinder: Option<ViewfinderStats>,
}

impl DisplayChain {
    /// Отсоединяет цель и решает судьбу пайплайна: уничтожить (GPU свободен) или намеренно оставить
    /// в утечке (`detach` не удался — кадры в полёте могут исполняться, VUID-vkDestroyPipeline-00765).
    ///
    /// Для камеры сначала освобождается сессия показа: дождаться своих сабмитов, вернуть лизинги камере
    /// (или выбросить, если GPU завис), и только потом отсоединять цель.
    fn release(self) -> ChainRelease {
        let Self { target, painter } = self;
        // Пайплайн хранится как «владелец, которого надо дожить до конца работы цели»: уничтожается
        // обычным drop после успешного detach или забывается (утечка) при зависшем GPU.
        let (pipeline_owner, camera, viewfinder): (Box<dyn std::any::Any>, _, _) = match painter {
            Painter::TestPattern(pattern) => (Box::new(pattern), None, None),
            Painter::Camera { pipelines, session } => {
                let shutdown = session.shutdown(&target);
                (
                    Box::new(pipelines),
                    Some(shutdown.diagnostics),
                    Some(shutdown.viewfinder),
                )
            }
        };
        match target.detach() {
            Ok(surface) => {
                // Только ПОСЛЕ detach: GPU больше не исполняет кадры с этим пайплайном.
                drop(pipeline_owner);
                ChainRelease {
                    surface,
                    detach_error: None,
                    camera,
                    viewfinder,
                }
            }
            Err(DetachError { error, surface }) => {
                tracing::error!(
                    target: LOG_TARGET,
                    %error,
                    "detach не удался: пайплайн показа намеренно НЕ уничтожается (утечка), кадры в полёте могут его исполнять"
                );
                std::mem::forget(pipeline_owner);
                ChainRelease {
                    surface,
                    detach_error: Some(error),
                    camera,
                    viewfinder,
                }
            }
        }
    }
}

/// Живой показ одной surface.
pub(super) struct AttachedDisplay {
    /// `None` только внутри `release`/`Drop` (после снятия цепочки).
    chain: Option<DisplayChain>,
    /// Окно, которое держит бэкенд сам (только ПК-стенд: цель работает на `Headless`,
    /// а `NativeSurface` надо вернуть при `detach`). На Android окно внутри цели.
    held_surface: Option<NativeSurface>,
    /// Контекст GPU (для пересоздания пайплайна).
    context: GpuContext,
    /// Последний известный размер surface (для повторного пересоздания).
    size: SurfaceSize,
    /// Прошлый показ вернул `SUBOPTIMAL`: на следующем кадре просим поток пересоздать цепочку.
    recreate_pending: bool,
    present_history: PresentHistory,
    /// Как ставить желаемое время показа (упреждение от ожидаемого vsync).
    present_time: PresentTimePolicy,
    /// Последний период экрана от драйвера (`refresh_cycle`), обновляется на каждом опросе
    /// диагностики (`display_info`, раз в `diagnostics_poll_interval_ms`), чтобы не
    /// спрашивать драйвер на каждом кадре. `Cell`: опрос идёт через `&self`.
    measured_refresh_period: Cell<Option<Duration>>,
    /// Часы порта: сроки и «сейчас» команд видеопути, позднего захвата и новой сессии камеры.
    time: SharedTimeSource,
    /// Замер CPU последнего кадра; поток забирает его сразу после `render_and_present`.
    last_frame_cpu_timing: Option<FrameCpuTiming>,
    /// Картинка swapchain, выданная на тике, который пропущен как «ничего не изменилось» (решение 214): ждёт
    /// следующего рисуемого тика вместо нового acquire.
    frame_hold: FrameHold,
    /// Измеритель видеопути бэкенда (кадр экрана: стадии CPU, подавленные тики).
    path_timing: Arc<PathTimingRecorder>,
    /// Сколько можно ждать экран на тике, пока видеопуть взведён (`video_steps.display_acquire_budget_ms`).
    armed_acquire_budget: Duration,
    /// Когда отдавать кадр экрана в показ при взведённом видеопути (`video_path_ab.display_present`).
    display_present: crate::config::DisplayPresentTiming,
}

impl AttachedDisplay {
    /// Поднимает цепочку и пайплайн. При любой ошибке ничего не остаётся живым: окно
    /// (и `presentation`, и `held_surface`) уничтожено, как требует контракт `DisplayBackend`.
    #[expect(
        clippy::too_many_arguments,
        reason = "всё, что сессии показа отдаёт бэкенд при создании"
    )]
    pub(super) fn attach(
        context: &GpuContext,
        config: &VulkanBackendConfig,
        presentation: PresentationSurface,
        held_surface: Option<NativeSurface>,
        size: SurfaceSize,
        camera: Option<CameraAttach<'_>>,
        path_timing: Arc<PathTimingRecorder>,
        time: SharedTimeSource,
    ) -> Result<Self, AttachError> {
        let target = match DisplayTarget::attach(context, presentation, config.display_target_config(size)) {
            Ok(target) => target,
            Err(failure) => {
                // Окно из ошибки отпускаем сразу (drop на выходе), в бэкенде ничего не остаётся.
                let (kind, error) = classify_swapchain_error("create_display_target", &failure.error);
                return Err(match kind {
                    FailureKind::SurfaceLost => AttachError::SurfaceRejected(error),
                    FailureKind::Other => AttachError::SwapchainFailed(error),
                });
            }
        };
        let info = match target.info() {
            Ok(info) => info,
            Err(error) => {
                return Err(AttachError::SwapchainFailed(
                    classify_swapchain_error("display_target_info", &error).1,
                ));
            }
        };
        // Ошибка здесь: `target` уничтожится Drop-ом (с ожиданием GPU), рисовальщика ещё нет.
        let painter = match camera {
            None => Painter::TestPattern(
                TestPattern::new(context, info.format)
                    .map_err(|error| AttachError::SwapchainFailed(gpu_backend_error("create_test_pattern", &error)))?,
            ),
            Some(camera) => create_camera_painter(context, config, &info, camera, Arc::clone(&time))?,
        };
        Ok(Self {
            chain: Some(DisplayChain { target, painter }),
            held_surface,
            context: context.clone(),
            size,
            recreate_pending: false,
            present_history: PresentHistory::new(config.presentation_history_capacity),
            present_time: config.present_time_policy(),
            measured_refresh_period: Cell::new(None),
            time,
            last_frame_cpu_timing: None,
            frame_hold: FrameHold::default(),
            path_timing,
            armed_acquire_budget: config.video_steps.display_acquire_budget(),
            display_present: config.video_path_ab.display_present,
        })
    }

    /// Взводит тестовый шов отказа цели (только для тестов с feature `fault-injection`).
    #[cfg(feature = "fault-injection")]
    pub(super) fn inject_fault(&mut self, fault: gpu_vulkan::swapchain::InjectedFault) -> Result<(), BackendError> {
        let chain = self.chain.as_mut().ok_or_else(|| chain_missing("inject_fault"))?;
        chain
            .target
            .inject_fault(fault)
            .map_err(|error| classify_swapchain_error("inject_fault", &error).1)
    }

    /// Один кадр: acquire -> паттерн -> present. Исходы разведены по смыслу (см. `PresentOutcome`).
    ///
    /// Попутно меряет CPU кадра ([`FrameCpuTiming`]): время в `acquire_frame` и путь от захвата
    /// кадра камеры до возврата из сабмита. Замер — только чтение монотонных часов, без ожиданий.
    /// `ui` — состояние UI-прохода бэкенда: без установленного источника кадр не меняется.
    /// Снаружи зовётся обёртка `metered_frame::render_and_present` (общее время кадра для измерителя видеопути).
    fn render_and_present_stages(&mut self, timing: FrameTiming, ui: &mut UiOverlayState) -> PresentOutcome {
        self.last_frame_cpu_timing = None;
        // Прошлый показ был SUBOPTIMAL: сначала пересоздание (его сделает поток через resize).
        if self.recreate_pending {
            return PresentOutcome::NeedsRecreate;
        }
        // Шаги видео здесь НЕ идут: поток рендера запускает их сам, по приходу кадра камеры и по готовности GPU
        // (`RenderWorker::drive_video_steps`), и экран тик за тиком компонует уже готовый выход цепочки. Медленный
        // показ (acquire, `queue_present`) поэтому не откладывает обработку кадров и подачу их кодеру.
        // Замер A/B: экран не рисуем и не показываем (шаги видео выше уже прошли, кодер питается как обычно).
        if self.screen_presentation_suppressed() {
            self.path_timing.note_display_frame_suppressed();
            return PresentOutcome::DisplaySuppressed;
        }
        // Показ прошлого кадра экрана, ждавший готовности GPU, уходит до нового кадра; не ушёл — такт пропускается.
        match self.settle_screen_present_within(self.armed_acquire_budget) {
            Ok(screen_present::ScreenPresentState::Clear) => {}
            Ok(screen_present::ScreenPresentState::StillWaiting) => {
                self.path_timing.note_display_tick_skipped_previous_present_pending();
                self.journal_tick_cause(TickCause::PreviousPresentPending);
                return PresentOutcome::TimedOut;
            }
            Err(error) => return failure_outcome("queue_present", &error),
        }
        // Решение о бюджете ожидания берётся до заимствования цепочки.
        let armed_video = self.video_workload() == crate::viewfinder::VideoWorkload::Armed;
        let Some(chain) = self.chain.as_mut() else {
            return PresentOutcome::Failed(chain_missing("render_and_present"));
        };
        let acquire_started = read_monotonic_clock();
        // Придержанная картинка пропущенного тика заменяет acquire: цель новую не выдаст, пока та не завершена.
        let held = self.frame_hold.take();
        let reused_held = held.is_some();
        let acquired = match held {
            Some(frame) => Ok(AcquireOutcome::Ready(frame)),
            // Взведённый видеопуть ждёт экран лишь короткий бюджет: стоять в acquire, пока кадры камеры ждут обработки,
            // нельзя. Не дождались — кадр экрана пропущен (считается), кодеру это не стоит ни кадра.
            None if armed_video => chain.target.acquire_frame_within(self.armed_acquire_budget),
            None => chain.target.acquire_frame(),
        };
        let acquire_finished = read_monotonic_clock();
        if !reused_held {
            // Придержанная картинка acquire не делала: в сводку идут только настоящие ожидания.
            metered_frame::note_acquire_wait(&self.path_timing, &chain.target);
        }
        let acquire_wait = elapsed_between(acquire_started, acquire_finished);
        // Кадр, не дошедший до показа, тоже даёт замер acquire (таймаут — самое интересное в нём).
        // Нечитаемые часы дают `None`: ноль вместо замера исказил бы статистику.
        self.last_frame_cpu_timing = acquire_wait.map(|acquire_wait| FrameCpuTiming {
            acquire_wait,
            latch_wait: Duration::ZERO,
            latch_result: LatchWaitResult::NotRequested,
            latch_to_submit: None,
        });
        let frame = match acquired {
            Ok(AcquireOutcome::Ready(frame)) if reused_held => AcquiredFrame::HeldFromSkippedTick(frame),
            Ok(AcquireOutcome::Ready(frame)) => AcquiredFrame::Fresh(frame),
            Ok(AcquireOutcome::TimedOut) => {
                if armed_video {
                    self.path_timing.note_display_tick_skipped_screen_busy();
                }
                self.journal_tick_cause(TickCause::ScreenBusy);
                return PresentOutcome::TimedOut;
            }
            Ok(AcquireOutcome::NeedsRecreate) => return PresentOutcome::NeedsRecreate,
            Err(error) => return failure_outcome("acquire_frame", &error),
        };
        // Поздний захват: ждём `latch_at` (если включён и показывается камера), и стоимость кадра
        // считаем от конца ожидания — само ожидание в неё не входит.
        let latch_result = self.wait_for_camera_latch(&timing.target.latch);
        let latch_moment = match latch_result {
            LatchWaitResult::NotRequested => acquire_finished,
            LatchWaitResult::Waited | LatchWaitResult::RefusedBeyondBudget | LatchWaitResult::ClockFailed => {
                read_monotonic_clock()
            }
        };
        let outcome = self.draw_and_present_acquired(frame, timing, ui);
        let submitted = read_monotonic_clock();
        if let Some(cpu_timing) = self.last_frame_cpu_timing.as_mut() {
            cpu_timing.latch_wait = elapsed_between(acquire_finished, latch_moment).unwrap_or(Duration::ZERO);
            cpu_timing.latch_result = latch_result;
            // Пропущенный тик не стоил кадра: его дешёвый путь (опрос, сравнение) не должен разбавлять оценку
            // стоимости настоящего кадра, по которой выбирается линия и момент позднего захвата.
            cpu_timing.latch_to_submit = match outcome {
                PresentOutcome::SkippedUnchanged => None,
                _ => elapsed_between(latch_moment, submitted),
            };
            if let (Some(cost), Some(latch), Some(submitted)) = (cpu_timing.latch_to_submit, latch_moment, submitted)
                && cost >= SLOW_FRAME_DEBUG_LOG_THRESHOLD
            {
                tracing::debug!(
                    target: LOG_TARGET,
                    latch_ns = latch.as_nanos(),
                    submitted_ns = submitted.as_nanos(),
                    cost_ms = cost.as_secs_f64() * 1_000.0,
                    "долгий кадр видоискателя: захват → сабмит"
                );
            }
        }
        // После заполнения замера кадра: стадия «ожидание захвата» берётся из него же.
        self.note_frame_submit_stages(latch_result, &outcome);
        outcome
    }

    /// Ждёт момента позднего захвата, если он включён и камера опрашивается именно на этом тике (см.
    /// `timing::wait_for_latch`). При взведённом видеопути очередь кадров камеры вычерпывают шаги видео по приходу
    /// кадра, а экран компонует готовый выход цепочки: опрашивать на тике нечего, и ждать момента захвата значило бы
    /// спать (до ~9 мс на кадр) зря, пока кодер ждёт. Поэтому там поздний захват не применяется; в фото-режиме он
    /// работает как раньше.
    fn wait_for_camera_latch(&self, plan: &FrameLatchPlan) -> LatchWaitResult {
        let draws_camera = matches!(
            self.chain.as_ref().map(|chain| &chain.painter),
            Some(Painter::Camera { .. })
        );
        let camera_polled_on_tick = draws_camera && self.video_workload() == crate::viewfinder::VideoWorkload::Idle;
        timing::wait_for_latch(plan, camera_polled_on_tick, self.time.as_ref())
    }

    /// Замер CPU последнего кадра (выдаётся один раз).
    pub(super) fn take_frame_cpu_timing(&mut self) -> Option<FrameCpuTiming> {
        self.last_frame_cpu_timing.take()
    }

    /// Времена кадров на GPU, собранные сессией камеры (тестовый паттерн GPU не меряет — пусто).
    pub(super) fn drain_frame_gpu_timings(&mut self) -> Vec<FrameGpuTiming> {
        match self.chain.as_mut().map(|chain| &mut chain.painter) {
            Some(Painter::Camera { session, .. }) => session.drain_frame_gpu_timings(),
            _ => Vec::new(),
        }
    }

    /// Рисует содержимое в полученную картинку swapchain и ставит её на показ.
    fn draw_and_present_acquired(
        &mut self,
        frame: AcquiredFrame,
        timing: FrameTiming,
        ui: &mut UiOverlayState,
    ) -> PresentOutcome {
        // Правило «когда отдавать показ» читает состояние видеопути: решается до заимствования цепочки.
        let present_timing = self.screen_present_timing();
        let Some(chain) = self.chain.as_mut() else {
            return PresentOutcome::Failed(chain_missing("draw_and_present"));
        };
        // Время показа: чуть раньше ожидаемого vsync ВЫБРАННОЙ линии кадра, чтобы дрожание метки
        // не переносило кадр на следующий vsync (см. `present_time`).
        let request = PresentRequest {
            desired_present_time: Some(
                self.present_time
                    .desired_present_time(timing.expected_present(), self.measured_refresh_period.get()),
            ),
            timing: present_timing,
        };
        // К этому моменту ожидание позднего захвата (если включено) уже прошло: сессия камеры
        // забирает кадр этого vsync — ровно один опрос потока на кадр показа (политика потока решает,
        // самый свежий это кадр или старейший из буфера видоискателя, решение 53). Весь план (`timing.target`: линия, срок, `latch_at`)
        // в области видимости — его можно передать сессии камеры параметром.
        let presented = match &mut chain.painter {
            Painter::TestPattern(pattern) => {
                // Тестовый паттерн кадры не пропускает: придержанной картинки у него не бывает.
                let frame = frame.into_display_frame();
                // Паттерн показывает младшие 32 бита номера кадра: счётчик в метке циклический.
                let pattern_frame = u32::try_from(timing.frame_index & u64::from(u32::MAX)).unwrap_or(u32::MAX);
                if let Err(error) = pattern.record(
                    frame.command_buffer(),
                    frame.pattern_target(),
                    pattern_frame,
                    frame.transform(),
                ) {
                    // Кадр нельзя бросить: возвращаем картинку цели, иначе она потеряет слот.
                    if let Err(abandon_error) = chain.target.abandon_frame(frame) {
                        tracing::warn!(target: LOG_TARGET, %abandon_error, "не удалось вернуть неотрисованный кадр");
                    }
                    return PresentOutcome::Failed(gpu_backend_error("record_test_pattern", &error));
                }
                chain.target.present(frame, request)
            }
            Painter::Camera { pipelines, session } => {
                // UI строится к моменту показа ЭТОГО кадра (ожидаемый vsync выбранной линии).
                let mut ui_frame = UiOverlayFrame {
                    state: ui,
                    present_time: timing.expected_present(),
                };
                match session.draw_and_present(
                    &mut chain.target,
                    pipelines,
                    frame,
                    request,
                    timing.frame_index,
                    &mut ui_frame,
                ) {
                    Ok(FrameDisposition::Presented(outcome)) => Ok(outcome),
                    Ok(FrameDisposition::SkippedUnchanged(frame)) => {
                        // Ничего не нарисовано и не показано: картинку придерживаем, экран держит прежний кадр.
                        self.frame_hold.put(frame, &mut chain.target);
                        return PresentOutcome::SkippedUnchanged;
                    }
                    Err(CameraDrawError::Swapchain(error)) => Err(error),
                    Err(CameraDrawError::Record(error)) => {
                        return PresentOutcome::Failed(gpu_backend_error("record_camera_preview", &error));
                    }
                }
            }
        };
        match presented {
            // Отложенный показ записывается в историю сразу: номер показа известен при сабмите, а отдача идёт позже.
            Ok(GpuPresentOutcome::Presented { present_id } | GpuPresentOutcome::Deferred { present_id }) => {
                self.present_history.record(present_id, timing.frame_index);
                PresentOutcome::Presented
            }
            Ok(GpuPresentOutcome::Suboptimal { present_id }) => {
                // Кадр показан; цепочку пересоздадим на следующем тике.
                self.present_history.record(present_id, timing.frame_index);
                self.recreate_pending = true;
                PresentOutcome::Presented
            }
            Ok(GpuPresentOutcome::NeedsRecreate) => PresentOutcome::NeedsRecreate,
            Err(error) => failure_outcome("queue_present", &error),
        }
    }

    /// Пересоздаёт цепочку под размер; при смене формата заново создаёт пайплайн.
    pub(super) fn resize(&mut self, size: SurfaceSize) -> Result<(), BackendError> {
        let chain = self.chain.as_mut().ok_or_else(|| chain_missing("resize"))?;
        self.frame_hold.discard(&mut chain.target);
        match chain.target.recreate(Some(size)) {
            Ok(RecreateOutcome::Recreated { format_changed }) => {
                self.size = size;
                self.recreate_pending = false;
                // Показы старой цепочки отчитаться уже не смогут: поток вычерпал их до resize.
                self.present_history.clear();
                if format_changed {
                    self.rebuild_painter()?;
                }
                // Номера показов начались заново: журнал показов снимков тоже.
                if let Some(Painter::Camera { session, .. }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
                    session.note_presents_restarted();
                }
                Ok(())
            }
            // Размер нулевой (окно свёрнуто): цепочка остаётся устаревшей, acquire снова
            // потребует пересоздания, когда размер появится.
            Ok(RecreateOutcome::Deferred(_)) => {
                self.size = size;
                Ok(())
            }
            Err(error) => Err(classify_swapchain_error("recreate_swapchain", &error).1),
        }
    }

    /// Сколько показов ждут записи display timing (тестовый шов).
    #[cfg(feature = "fault-injection")]
    pub(super) fn present_history_len(&self) -> usize {
        self.present_history.len()
    }

    /// Новый пайплайн под новый формат (для камеры пересоздаётся только предпросмотр, сессия живёт дальше). Старый уничтожается, когда цель дождалась СВОИХ сабмитов
    /// (fence'ы кольца, с таймаутом): `vkDeviceWaitIdle` на весь GPU не нужен и не ограничен по
    /// времени. Показы на пайплайн не ссылаются, поэтому их ждать не требуется.
    pub(super) fn rebuild_painter(&mut self) -> Result<(), BackendError> {
        let chain = self.chain.as_mut().ok_or_else(|| chain_missing("rebuild_painter"))?;
        let info = chain
            .target
            .info()
            .map_err(|error| classify_swapchain_error("display_target_info", &error).1)?;
        chain
            .target
            .wait_for_submitted_frames()
            .map_err(|error| classify_swapchain_error("wait_for_submitted_frames_before_pattern_rebuild", &error).1)?;
        match &mut chain.painter {
            Painter::TestPattern(pattern) => {
                *pattern = TestPattern::new(&self.context, info.format)
                    .map_err(|error| gpu_backend_error("rebuild_test_pattern", &error))?;
            }
            Painter::Camera { pipelines, .. } => {
                pipelines
                    .rebuild_for_format(&info)
                    .map_err(|error| gpu_backend_error("rebuild_camera_pipelines", &error))?;
                // Объекты приборов сброшены вместе с форматом. Поднимает их владелец цепочки по СВЕЖЕМУ запросу
                // (`prepare_scopes_between_frames` после `resize`): здесь запрос взять неоткуда, а закэшированный
                // мог устареть.
            }
        }
        Ok(())
    }

    /// Счётчики показа кадров камеры (`None` — показывается тестовый паттерн).
    pub(super) fn camera_diagnostics(&self) -> Option<CameraStreamDiagnostics> {
        match &self.chain.as_ref()?.painter {
            Painter::Camera { session, .. } => Some(session.diagnostics()),
            Painter::TestPattern(_) => None,
        }
    }

    /// Лента для снимков за прошлые кадры (`None` — камеры нет).
    pub(super) fn take_still_feed(&mut self) -> Option<StillFeed> {
        match &mut self.chain.as_mut()?.painter {
            Painter::Camera { session, .. } => Some(session.take_still_feed()),
            Painter::TestPattern(_) => None,
        }
    }

    /// Общее кольцо гироскопа живого видоискателя для шумодава снимков (без второй подписки на датчик).
    pub(super) fn denoise_gyro_ring(&self) -> Option<std::sync::Arc<shell_contract::motion::MotionRing>> {
        match &self.chain.as_ref()?.painter {
            Painter::Camera { pipelines, .. } => pipelines.denoise_gyro_ring(),
            Painter::TestPattern(_) => None,
        }
    }

    /// Диагностика видоискателя (`None` — показывается тестовый паттерн).
    pub(super) fn viewfinder_diagnostics(&mut self) -> Option<ViewfinderDiagnostics> {
        match &mut self.chain.as_mut()?.painter {
            Painter::Camera { session, pipelines } => {
                // Приращения приборов последних записанных кадров ещё в цепочке: забираем перед снимком.
                session.note_scope_events(&pipelines.take_scope_events());
                let mut diagnostics = session.viewfinder_diagnostics();
                diagnostics.scopes.residency = pipelines.scope_residency();
                diagnostics.scopes.float32_controls = pipelines.scope_float32_controls();
                let (denoise_bytes, alignment_bytes) = pipelines.denoise_memory_bytes();
                diagnostics.denoise.denoise_gpu_bytes = denoise_bytes;
                diagnostics.denoise.alignment_gpu_bytes = alignment_bytes;
                Some(diagnostics)
            }
            Painter::TestPattern(_) => None,
        }
    }

    /// Создать рендер UI заранее (между кадрами), если показ идёт с камерой; иначе ничего.
    pub(super) fn prepare_ui_overlay(&mut self) -> Result<(), ui_render_vulkan::UiRenderError> {
        match self.chain.as_mut().map(|chain| &mut chain.painter) {
            Some(Painter::Camera { pipelines, .. }) => pipelines.prepare_ui_overlay(),
            _ => Ok(()),
        }
    }

    /// Готовит объекты цветовых приборов МЕЖДУ кадрами под желание `demand` (см. `ScopePass`): создание набора и
    /// картинки не должно происходить внутри записи кадра. Без камеры ничего не делает.
    pub(super) fn prepare_scopes(&mut self, demand: Option<scope_contract::ScopeRequest>) {
        if let Some(Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.prepare_scopes_between_frames(demand);
        }
    }

    /// После паузы показанный кадр неизвестен.
    pub(super) fn forget_shown_frame(&mut self) {
        if let Some(Painter::Camera { session, .. }) = self.chain.as_mut().map(|c| &mut c.painter) {
            session.forget_shown_frame();
        }
    }

    /// Сообщает шумодаву о жизненном сбросе (выход из фона / потеря поверхности).
    pub(super) fn note_denoise_lifecycle_reset(&mut self, cause: denoise_model::MemoryResetCause) {
        if let Some(Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|c| &mut c.painter) {
            pipelines.note_denoise_lifecycle_reset(cause);
        }
    }

    /// Новые настройки видоискателя для живой сессии показа.
    pub(super) fn apply_viewfinder_settings(&mut self, settings: ViewfinderSettings) {
        if let Some(Painter::Camera { session, pipelines }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.sync_denoise_mode(
                settings.effective_denoise_mode(),
                settings.denoise_alignment,
                settings.effective_denoise_policy(),
                settings.denoise_strength,
            );
            session.apply_settings(settings);
        }
    }

    /// Переводит видоискатель во временный bypass на время быстрой серии снимков (`StillBurst`).
    pub(super) fn notify_still_burst_bypass(&mut self) {
        if let Some(Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.notify_still_burst_bypass();
        }
    }

    /// Читает содержимое изображения видоискателя (тестовый шов): размер кадра и пиксели `[r, g, b, a]`
    /// построчно сверху вниз. `Ok(None)` — камеры нет или ISP ещё не записал ни одного кадра.
    #[cfg(feature = "test-support")]
    pub(super) fn read_viewfinder_image(&self) -> Result<Option<ViewfinderReadback>, GpuError> {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(Painter::Camera { pipelines, .. }) => pipelines.read_live_picture(),
            _ => Ok(None),
        }
    }

    /// Читает содержимое удержанного кадра (тестовый шов). `Ok(None)` — удержания нет.
    #[cfg(feature = "test-support")]
    pub(super) fn read_held_image(&self) -> Result<Option<ViewfinderReadback>, GpuError> {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(Painter::Camera { pipelines, .. }) => pipelines.read_held_picture(),
            _ => Ok(None),
        }
    }

    /// Параметры цепочки в нейтральном виде; ошибка запроса логируется, а не глотается.
    pub(super) fn display_info(&self) -> Option<DisplayInfo> {
        let target = &self.chain.as_ref()?.target;
        let info = target
            .info()
            .inspect_err(|error| tracing::warn!(target: LOG_TARGET, %error, "info цели недоступна"))
            .ok()?;
        let refresh_cycle = target
            .refresh_cycle()
            .inspect_err(|error| tracing::warn!(target: LOG_TARGET, %error, "refresh_cycle недоступен"))
            .ok()
            .flatten();
        self.measured_refresh_period.set(refresh_cycle);
        Some(display_info(&info, refresh_cycle))
    }

    /// Полное освобождение: дождаться GPU, уничтожить цепочку и вернуть окно, затем паттерн
    /// (если GPU освободился).
    pub(super) fn release(mut self) -> ReleaseReport {
        let held_surface = self.held_surface.take();
        if let Some(chain) = self.chain.as_mut() {
            self.frame_hold.discard(&mut chain.target);
        }
        let Some(chain) = self.chain.take() else {
            return ReleaseReport {
                surface: held_surface,
                error: Some(chain_missing("release")),
                camera: None,
                viewfinder: None,
            };
        };
        let ChainRelease {
            surface,
            detach_error,
            camera,
            viewfinder,
        } = chain.release();
        ReleaseReport {
            surface: reclaim_window(surface, held_surface),
            error: detach_error.map(|error| gpu_backend_error("detach_display_target", &error)),
            camera,
            viewfinder,
        }
    }
}

impl AttachedDisplay {
    /// Цель показа живой цепочки — для снимка экрана на ПК (E154); цепочки нет — `None`.
    #[cfg(not(target_os = "android"))]
    pub(super) fn display_target_mut(&mut self) -> Option<&mut DisplayTarget> {
        self.chain.as_mut().map(|chain| &mut chain.target)
    }
}

impl Drop for AttachedDisplay {
    /// Показ уничтожен без `release` (например, бэкенд выброшен при паническом выходе): тот же
    /// порядок и то же правило утечки при зависшем GPU. Окно ПК-стенда отпускается вместе с полями.
    fn drop(&mut self) {
        if let Some(chain) = self.chain.as_mut() {
            self.frame_hold.discard(&mut chain.target);
        }
        if let Some(chain) = self.chain.take() {
            let ChainRelease { detach_error, .. } = chain.release();
            if let Some(error) = detach_error {
                tracing::error!(target: LOG_TARGET, %error, "показ уничтожен без release, GPU не освободился");
            }
        }
    }
}

/// Ошибка «цепочки нет»: показ уже освобождён (недостижимо через `VulkanDisplayBackend`, но не паникуем).
fn chain_missing(operation: &str) -> BackendError {
    BackendError {
        operation: operation.to_owned(),
        reason: "цепочка показа уже освобождена".to_owned(),
    }
}

/// Ошибка кадра -> исход потока: потеря surface отделена от прочих ошибок.
fn failure_outcome(operation: &str, error: &SwapchainError) -> PresentOutcome {
    match classify_swapchain_error(operation, error) {
        (FailureKind::SurfaceLost, _) => PresentOutcome::SurfaceLost,
        (FailureKind::Other, backend_error) => PresentOutcome::Failed(backend_error),
    }
}

/// Достаёт окно платформы: на Android оно лежит внутри возвращённой `PresentationSurface`,
/// на ПК-стенде цель работала на `Headless`, а окно хранил сам бэкенд.
fn reclaim_window(returned: PresentationSurface, held_surface: Option<NativeSurface>) -> Option<NativeSurface> {
    match returned {
        #[cfg(target_os = "android")]
        PresentationSurface::Android(window) => Some(window),
        PresentationSurface::Headless => held_surface,
        #[cfg(not(target_os = "android"))]
        PresentationSurface::Wayland(window) => Some(window),
    }
}
