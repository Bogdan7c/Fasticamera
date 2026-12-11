//! Раздел `timing` отчёта `video-budget`: сводки окна замера рендера (`render-loop::path_timing`) в миллисекундах,
//! округлённых до сотых. Нулевые и пустые поля в отчёт не пишутся (строка результата ограничена по размеру).
//!
//! Модуль только переводит единицы и форму: что значат стадии и окно, описано в `render_loop::path_timing::status`.
//! Время окна и пересчёт «в секунду» — в `video_budget_report`, там же известны часы телефона.

use std::time::Duration;

use std::collections::BTreeMap;

use render_loop::config::{
    DisplayPresentTiming, EncoderImageCount, EncoderWritePolicy, PreviewScalePolicy, VideoPerformanceHint,
};
use render_loop::path_timing::{
    DurationStats, EncoderAttachTiming, EncoderRouteCounters, EncoderSurfaceFacts, LongestIterationTiming,
    ThroughChainReason, VideoPathTiming,
};
use render_loop::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork};
use serde::Serialize;

use super::video_budget_hint_report::PerformanceHintReport;
use super::viewfinder_metrics::round2;

/// Вся работа, которую умеет подавлять замер, в порядке отчёта. Тест ниже сверяет её с маской из всех четырёх
/// работ: новую работу в `render-loop` нужно добавить сюда, иначе тест упадёт.
pub const ALL_SUPPRESSIBLE_WORK: [SuppressibleGpuWork; 4] = [
    SuppressibleGpuWork::ColorScopes,
    SuppressibleGpuWork::UiOverlayDrawing,
    SuppressibleGpuWork::ViewfinderDenoise,
    SuppressibleGpuWork::ScreenPresentation,
];

/// Какие работы подавлены в маске (имена — как в конфиге `video_path_ab`).
pub fn suppressed_work(mask: GpuWorkSuppression) -> Vec<SuppressibleGpuWork> {
    ALL_SUPPRESSIBLE_WORK
        .into_iter()
        .filter(|work| mask.suppresses(*work))
        .collect()
}

/// Длительность в миллисекундах, округлённая до сотых.
pub fn duration_ms(duration: Duration) -> f64 {
    round2(duration.as_secs_f64() * 1_000.0)
}

/// Сводка одной стадии в миллисекундах.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatsMs {
    pub samples: u64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    /// Выборки дольше диапазона корзин (100 мс): их перцентили не видят, поэтому они вынесены отдельно.
    #[serde(skip_serializing_if = "is_zero")]
    pub overflow_samples: u64,
}

impl StatsMs {
    /// `None`, если за окно не набралось ни одной выборки (стадия не работала).
    pub fn of(stats: &DurationStats) -> Option<Self> {
        (stats.samples > 0).then(|| Self {
            samples: stats.samples,
            mean_ms: duration_ms(stats.mean),
            p50_ms: duration_ms(stats.p50),
            p95_ms: duration_ms(stats.p95),
            p99_ms: duration_ms(stats.p99),
            max_ms: duration_ms(stats.max),
            overflow_samples: stats.overflow_samples,
        })
    }
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

fn all_zero<const N: usize>(counts: &[u64; N]) -> bool {
    counts.iter().all(|count| *count == 0)
}

fn is_blank<T: Default + PartialEq>(section: &T) -> bool {
    *section == T::default()
}

/// Круг потока рендера по CPU.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LoopCpuReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iteration: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vsync_wait: Option<StatsMs>,
    /// Шаги видео, запущенные пробуждениями потока (кадр камеры, опрос GPU, тик экрана).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_steps: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_frame: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advance_stills: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_wait_without_display: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_steps_without_display: Option<StatsMs>,
    #[serde(skip_serializing_if = "is_zero")]
    pub vsync_wait_timeouts: u64,
    /// Почему поток просыпался: по тику экрана, по приходу кадра камеры или по сроку (опрос GPU, служебная проверка).
    #[serde(skip_serializing_if = "is_blank")]
    pub wake_reasons: WakeReasonsReport,
    /// Самый длинный круг окна: из каких стадий он состоял (видно, что именно задержало поток).
    #[serde(skip_serializing_if = "is_blank")]
    pub longest_iteration: LongestIterationReport,
}

/// Причины пробуждения потока за окно.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WakeReasonsReport {
    pub display_ticks: u64,
    pub frame_arrivals: u64,
    /// Работа GPU видеопути закончилась: событие потока-ожидателя (`vkWaitSemaphores`), а не опрос по таймеру.
    pub gpu_completions: u64,
    pub timers: u64,
}

/// Самый длинный круг потока окна, мс (стадии могут не складываться в итог: часть времени вне замеренных стадий).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LongestIterationReport {
    pub total_ms: f64,
    pub event_handling_ms: f64,
    pub video_steps_ms: f64,
    pub vsync_wait_ms: f64,
    pub render_frame_ms: f64,
    pub advance_stills_ms: f64,
    pub publish_ms: f64,
    /// Номер круга в окне.
    pub iteration_number: u64,
}

impl LongestIterationReport {
    fn of(longest: &LongestIterationTiming) -> Self {
        let ms = |duration: Duration| round2(duration.as_secs_f64() * 1_000.0);
        Self {
            total_ms: ms(longest.total),
            event_handling_ms: ms(longest.event_handling),
            video_steps_ms: ms(longest.video_steps),
            vsync_wait_ms: ms(longest.vsync_wait),
            render_frame_ms: ms(longest.render_frame),
            advance_stills_ms: ms(longest.advance_stills),
            publish_ms: ms(longest.publish),
            iteration_number: longest.iteration_number,
        }
    }
}

/// Кадр экрана по CPU.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DisplayFrameCpuReport {
    #[serde(skip_serializing_if = "is_zero")]
    pub frames_started: u64,
    /// Тики показа, которые пропущены целиком подавлением `screen_presentation`.
    #[serde(skip_serializing_if = "is_zero")]
    pub frames_display_suppressed: u64,
    /// Тики, пропущенные потому, что экран не освободился за короткий бюджет ожидания взведённого видеопути: кадр
    /// экрана потерян, файл — нет.
    #[serde(skip_serializing_if = "is_zero")]
    pub ticks_skipped_screen_busy: u64,
    /// Тики, пропущенные потому, что прежний кадр экрана ещё не отдан на показ (показ ждёт конца работы GPU над
    /// ним, `display_present = after_gpu_done`): кадр экрана потерян, файл — нет.
    #[serde(skip_serializing_if = "is_zero")]
    pub ticks_skipped_previous_present_pending: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot_fence_wait: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquire_image: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latch_wait: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_plan: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submit: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_present: Option<StatsMs>,
    /// Время от сабмита кадра экрана до отдачи его на показ (при отложенном показе: сколько GPU работал над кадром).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submit_to_present: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_total: Option<StatsMs>,
}

/// Шаг видео по CPU.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct VideoStepCpuReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<StatsMs>,
    #[serde(skip_serializing_if = "is_zero")]
    pub steps_submitted: u64,
    /// Кадры, вытесненные из очереди видоискателя за окно, ВСЕ (и вне записи). Потери записи считаются раздельно в
    /// `losses` (`queue_overflow_frames` в записи, `camera_lost_frames` — только камера).
    #[serde(skip_serializing_if = "is_zero")]
    pub queue_overflow_frames: u64,
}

/// Что поверхность кодера сообщила о себе.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SurfaceFactsReport {
    pub min_image_count: u32,
    pub max_image_count: u32,
    pub granted_image_count: u32,
    pub image_count_request: EncoderImageCount,
    pub supports_color_attachment: bool,
    pub supports_storage: bool,
    pub supports_transfer_dst: bool,
    pub supports_sampled: bool,
    pub supported_usage_bits: u32,
    /// Итог проверки прямой записи в картинки кодера: `available` или `blocked_*` с причиной (см. журнал подключения).
    pub direct_write: &'static str,
}

impl From<&EncoderSurfaceFacts> for SurfaceFactsReport {
    fn from(facts: &EncoderSurfaceFacts) -> Self {
        Self {
            min_image_count: facts.min_image_count,
            max_image_count: facts.max_image_count,
            granted_image_count: facts.granted_image_count,
            image_count_request: facts.image_count_request,
            supports_color_attachment: facts.supports_color_attachment,
            supports_storage: facts.supports_storage,
            supports_transfer_dst: facts.supports_transfer_dst,
            supports_sampled: facts.supports_sampled,
            supported_usage_bits: facts.supported_usage_bits,
            direct_write: facts.direct_write.label(),
        }
    }
}

/// Стадии построения цели кодера на служебном потоке, миллисекунды (нулевые не пишутся).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttachBuildReport {
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub surface_create_ms: f64,
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub surface_query_ms: f64,
    /// `vkCreateSwapchainKHR`: главный подозреваемый в остановке старта записи на телефоне.
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub swapchain_create_ms: f64,
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub images_and_views_ms: f64,
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub compositor_ms: f64,
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub sync_objects_ms: f64,
    #[serde(skip_serializing_if = "is_zero_ms")]
    pub pip_compositor_ms: f64,
    pub total_ms: f64,
}

/// Подключение кодера в начале записи: что осталось на потоке рендера (`*_on_render_thread_ms` должны быть долями
/// миллисекунды), что ушло на служебный поток и сколько запись ждала кодер (`command_to_installed_ms` = сдвиг старта).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttachReport {
    /// Номер подключения с запуска потока рендера (1 — первое).
    pub attach_number: u64,
    pub command_on_render_thread_ms: f64,
    pub install_on_render_thread_ms: f64,
    pub job_start_delay_ms: f64,
    pub job_total_ms: f64,
    pub ready_to_install_ms: f64,
    pub command_to_installed_ms: f64,
    pub build: AttachBuildReport,
}

fn is_zero_ms(value: &f64) -> bool {
    *value == 0.0
}

impl From<&EncoderAttachTiming> for AttachReport {
    fn from(attach: &EncoderAttachTiming) -> Self {
        Self {
            attach_number: attach.attach_number,
            command_on_render_thread_ms: duration_ms(attach.command_on_render_thread),
            install_on_render_thread_ms: duration_ms(attach.install_on_render_thread),
            job_start_delay_ms: duration_ms(attach.job_start_delay),
            job_total_ms: duration_ms(attach.job_total),
            ready_to_install_ms: duration_ms(attach.ready_to_install),
            command_to_installed_ms: duration_ms(attach.command_to_installed),
            build: AttachBuildReport {
                surface_create_ms: duration_ms(attach.build.surface_create),
                surface_query_ms: duration_ms(attach.build.surface_query),
                swapchain_create_ms: duration_ms(attach.build.swapchain_create),
                images_and_views_ms: duration_ms(attach.build.images_and_views),
                compositor_ms: duration_ms(attach.build.compositor),
                sync_objects_ms: duration_ms(attach.build.sync_objects),
                pip_compositor_ms: duration_ms(attach.build.pip_compositor),
                total_ms: duration_ms(attach.build.total),
            },
        }
    }
}

/// Кодер: приём картинок, показ.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct EncoderReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquire_taken: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquire_no_free_image: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_present: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_still: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival_to_submit: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival_to_present: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<SurfaceFactsReport>,
    /// Подключение кодера к видеопути (одно на запись; сохраняется между окнами замера).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach: Option<AttachReport>,
}

/// GPU стадий шага видео.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct VideoStepGpuReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise_align: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isp_warp: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder_compose: Option<StatsMs>,
    /// Шаг видео целиком (метки первой и последней стадии).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_total: Option<StatsMs>,
}

/// GPU кадра экрана.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DisplayFrameGpuReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_total: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose: Option<StatsMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<StatsMs>,
}

/// Распределения: сколько шагов видео приходится на пробуждение потока и сколько кадров ждало в очереди.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DistributionsReport {
    /// Шагов за пробуждение на уровне круга потока: корзины `0, 1, 2, 3, 4+`.
    #[serde(skip_serializing_if = "all_zero")]
    pub steps_per_wake_thread_loop: [u64; 5],
    /// Сколько кадров ждало в очереди видоискателя на пробуждении: корзины `0, 1, 2, 3+`.
    #[serde(skip_serializing_if = "all_zero")]
    pub queued_frames_at_wake: [u64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_wait_at_step_start: Option<StatsMs>,
}

/// Маршруты кадра файла по принятым сабмитам шагов: сколько писалось прямо в картинку кодера и сколько шло через
/// картинку цепочки (по причинам). Нулевые поля в отчёт не пишутся.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct EncoderRoutesReport {
    /// Шагов, где готовый кадр записан прямо в картинку кодера.
    #[serde(skip_serializing_if = "is_zero")]
    pub direct: u64,
    /// Шагов через картинку цепочки, по причинам (только ненулевые): `no_file_frame` — кадра файла в шаге не было.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub through_chain: BTreeMap<&'static str, u64>,
}

impl EncoderRoutesReport {
    pub fn of(routes: &EncoderRouteCounters) -> Self {
        Self {
            direct: routes.direct,
            through_chain: ThroughChainReason::ALL
                .into_iter()
                .filter_map(|reason| {
                    let count = routes.through_chain_for(reason);
                    (count > 0).then_some((reason.label(), count))
                })
                .collect(),
        }
    }
}

/// Применённые переключатели A/B рендера.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SwitchesReport {
    pub encoder_image_count: EncoderImageCount,
    /// Прямая запись ISP в картинку кодера или перенос.
    pub encoder_write: EncoderWritePolicy,
    /// Политика размера превью прямого шага (из конфига).
    pub preview_scale: PreviewScalePolicy,
    /// Размер превью, который видеоцепочка реально выбрала при взводе (`not_chosen`, `full`, `half`).
    pub applied_preview: &'static str,
    /// Когда экран отдаётся на показ: сразу после сабмита или после конца работы GPU (из конфига; в режиме фото
    /// показ всегда немедленный).
    pub display_present: DisplayPresentTiming,
    /// Подсказка системе (ADPF) о работе шага видео: значение переключателя (состояние сессии — в секции
    /// `performance_hint`).
    pub performance_hint: VideoPerformanceHint,
    /// Чем поток узнаёт, что GPU закончил: `event` (поток-ожидатель будит поток), `polling_*` (запасной опрос по
    /// таймеру, с причиной), `not_attached` (стенд без потока рендера).
    pub gpu_wake: &'static str,
    /// Маска подавления из конфига потока рендера (начальная), не из команды сценария.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub initial_gpu_work_suppression: Vec<SuppressibleGpuWork>,
}

/// Сводки окна замера целиком.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TimingReport {
    /// Номер окна рендера и сколько итераций потока в нём прошло.
    pub window_number: u64,
    pub window_iterations: u64,
    #[serde(skip_serializing_if = "is_blank")]
    pub loop_cpu: LoopCpuReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub display_frame_cpu: DisplayFrameCpuReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub video_step_cpu: VideoStepCpuReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub encoder: EncoderReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub video_step_gpu: VideoStepGpuReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub display_frame_gpu: DisplayFrameGpuReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub distributions: DistributionsReport,
    #[serde(skip_serializing_if = "is_blank")]
    pub encoder_routes: EncoderRoutesReport,
    /// Состояние подсказки системе по шагам видео (пакет P7); при выключенном переключателе не пишется.
    #[serde(skip_serializing_if = "is_blank")]
    pub performance_hint: PerformanceHintReport,
    pub switches: SwitchesReport,
}

impl TimingReport {
    pub fn of(timing: &VideoPathTiming) -> Self {
        let loop_cpu = &timing.loop_cpu;
        let display_cpu = &timing.display_frame_cpu;
        let step_cpu = &timing.video_step_cpu;
        let encoder = &timing.encoder;
        let step_gpu = &timing.video_step_gpu;
        let display_gpu = &timing.display_frame_gpu;
        let distributions = &timing.distributions;
        Self {
            window_number: timing.window.number,
            window_iterations: timing.window.iterations,
            loop_cpu: LoopCpuReport {
                iteration: StatsMs::of(&loop_cpu.iteration),
                vsync_wait: StatsMs::of(&loop_cpu.vsync_wait),
                video_steps: StatsMs::of(&loop_cpu.video_steps),
                render_frame: StatsMs::of(&loop_cpu.render_frame),
                advance_stills: StatsMs::of(&loop_cpu.advance_stills),
                publish: StatsMs::of(&loop_cpu.publish),
                idle_wait_without_display: StatsMs::of(&loop_cpu.idle_wait_without_display),
                video_steps_without_display: StatsMs::of(&loop_cpu.video_steps_without_display),
                vsync_wait_timeouts: loop_cpu.vsync_wait_timeouts,
                wake_reasons: WakeReasonsReport {
                    display_ticks: loop_cpu.wake_reasons.display_ticks,
                    frame_arrivals: loop_cpu.wake_reasons.frame_arrivals,
                    gpu_completions: loop_cpu.wake_reasons.gpu_completions,
                    timers: loop_cpu.wake_reasons.timers,
                },
                longest_iteration: LongestIterationReport::of(&loop_cpu.longest_iteration),
            },
            display_frame_cpu: DisplayFrameCpuReport {
                frames_started: display_cpu.frames_started,
                frames_display_suppressed: display_cpu.frames_display_suppressed,
                ticks_skipped_screen_busy: display_cpu.ticks_skipped_screen_busy,
                ticks_skipped_previous_present_pending: display_cpu.ticks_skipped_previous_present_pending,
                slot_fence_wait: StatsMs::of(&display_cpu.slot_fence_wait),
                acquire_image: StatsMs::of(&display_cpu.acquire_image),
                latch_wait: StatsMs::of(&display_cpu.latch_wait),
                ui_plan: StatsMs::of(&display_cpu.ui_plan),
                record: StatsMs::of(&display_cpu.record),
                submit: StatsMs::of(&display_cpu.submit),
                queue_present: StatsMs::of(&display_cpu.queue_present),
                submit_to_present: StatsMs::of(&display_cpu.submit_to_present),
                frame_total: StatsMs::of(&display_cpu.frame_total),
            },
            video_step_cpu: VideoStepCpuReport {
                step: StatsMs::of(&step_cpu.step),
                steps_submitted: step_cpu.steps_submitted,
                queue_overflow_frames: step_cpu.queue_overflow_frames,
            },
            encoder: EncoderReport {
                acquire_taken: StatsMs::of(&encoder.acquire_taken),
                acquire_no_free_image: StatsMs::of(&encoder.acquire_no_free_image),
                queue_present: StatsMs::of(&encoder.queue_present),
                poll_still: StatsMs::of(&encoder.poll_still),
                arrival_to_submit: StatsMs::of(&encoder.arrival_to_submit),
                arrival_to_present: StatsMs::of(&encoder.arrival_to_present),
                surface: encoder.surface.as_ref().map(SurfaceFactsReport::from),
                attach: encoder.attach.as_ref().map(AttachReport::from),
            },
            video_step_gpu: VideoStepGpuReport {
                denoise_align: StatsMs::of(&step_gpu.denoise_align),
                isp_warp: StatsMs::of(&step_gpu.isp_warp),
                encoder_compose: StatsMs::of(&step_gpu.encoder_compose),
                step_total: StatsMs::of(&step_gpu.step_total),
            },
            display_frame_gpu: DisplayFrameGpuReport {
                frame_total: StatsMs::of(&display_gpu.frame_total),
                compose: StatsMs::of(&display_gpu.compose),
                ui: StatsMs::of(&display_gpu.ui),
            },
            distributions: DistributionsReport {
                steps_per_wake_thread_loop: distributions.steps_per_wake_thread_loop,
                queued_frames_at_wake: distributions.queued_frames_at_wake,
                frame_wait_at_step_start: StatsMs::of(&distributions.frame_wait_at_step_start),
            },
            encoder_routes: EncoderRoutesReport::of(&timing.encoder_routes),
            performance_hint: PerformanceHintReport::of(&timing.performance_hint),
            switches: SwitchesReport {
                encoder_image_count: timing.switches.encoder_image_count,
                encoder_write: timing.switches.encoder_write,
                preview_scale: timing.switches.preview_scale,
                applied_preview: timing.applied_preview.label(),
                display_present: timing.switches.display_present,
                performance_hint: timing.performance_hint.mode,
                gpu_wake: timing.gpu_wake.label(),
                initial_gpu_work_suppression: suppressed_work(timing.switches.initial_gpu_work_suppression),
            },
        }
    }
}

#[cfg(test)]
#[path = "video_budget_timing_report_tests.rs"]
mod tests;
