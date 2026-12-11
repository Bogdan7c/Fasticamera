//! Публичные типы раздела статуса `RenderStatus::video_path_timing` (сессия video 11a).
//!
//! Все типы — фиксированного размера (сводки и массивы счётчиков, без `Vec` и `String`): статус клонируется под
//! мьютексом на каждой итерации потока, а сводки пересчитываются только при опросе диагностики (раз в 250 мс).
//! `serde` здесь нет: сериализацией занимается приложение (как у остальных диагностик крейта).
//!
//! # Единицы и окно
//! Все длительности — `Duration`; сводка — [`DurationStats`] (`samples / mean / p50 / p95 / p99 / max`, перцентили
//! по корзинам: 0,1 мс до 100 мс и 1 мс до 1000 мс, дальше переполнение). Всё в разделе, кроме чисто накопительных полей ВНЕ окна, относится к текущему «окну замера»
//! ([`MeasurementWindowStatus`]): команда `TimingCommand::StartWindow` обнуляет сводки и счётчики и увеличивает
//! номер окна. Накопительные счётчики потерь `VideoProbeSinkDiagnostics` окном не затрагиваются.

pub use super::histogram::DurationStats;
use super::route::EncoderRouteCounters;
use crate::config::{DisplayPresentTiming, EncoderImageCount, EncoderWritePolicy, PreviewScalePolicy};
use crate::thread::VideoStepHintStatus;
use crate::viewfinder::GpuWorkSuppression;

/// Текущее окно замера.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MeasurementWindowStatus {
    /// Номер окна: 0 — с запуска потока, дальше растёт на 1 с каждой командой начала окна.
    pub number: u64,
    /// Сколько итераций потока рендера прошло в этом окне.
    pub iterations: u64,
}

/// CPU круга потока рендера (уровень `RenderWorker`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoopCpuTiming {
    /// Итерация целиком: от забора ящика до конца `sync_screen_wake`, КРОМЕ сна на ящике без показа. Снимок строится
    /// внутри итерации (в `publish`), поэтому текущая итерация в эту сводку попадает со следующим снимком.
    pub iteration: DurationStats,
    /// Ожидание vsync (`FrameClock::wait_next_frame`) — единственный штатный сон при показе.
    pub vsync_wait: DurationStats,
    /// Шаги видео, запущенные пробуждениями потока (по приходу кадра, опросу GPU и тику): всё время в шагах.
    pub video_steps: DurationStats,
    /// `render_frame` целиком (план линии, кадр бэкенда, учёт, опрос диагностики).
    pub render_frame: DurationStats,
    /// `advance_stills` после показа кадра.
    pub advance_stills: DurationStats,
    /// `publish`: клон статуса под мьютексом.
    pub publish: DurationStats,
    /// Без показа: сколько поток спал на ящике (`wait_for_events`).
    pub idle_wait_without_display: DurationStats,
    /// Без показа: шаги видео на пробуждении.
    pub video_steps_without_display: DurationStats,
    /// Сколько раз ожидание vsync кончилось таймаутом (тика не было).
    pub vsync_wait_timeouts: u64,
    /// Почему поток просыпался на часах кадров: тик экрана, приход кадра камеры, срок опроса GPU или служебной
    /// проверки. Видно, что видео будится событиями, а не только тактом.
    pub wake_reasons: WakeReasonCounts,
    /// Самый длинный круг окна и его стадии (одна запись, без истории).
    pub longest_iteration: LongestIterationTiming,
}

/// Почему поток проснулся на часах кадров.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeReason {
    /// Пришёл тик экрана.
    DisplayTick,
    /// Разбудил приход кадра камеры (или другое событие пульта `RenderWake`).
    FrameArrival,
    /// Истёк срок опроса: служебная проверка взведённого пути (или запасной опрос GPU без событий).
    Timer,
    /// Разбудило событие «GPU закончил»: шаг видео или кадр экрана с отложенным показом (поток-ожидатель).
    GpuDone,
}

/// Счётчики причин пробуждения за окно.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeReasonCounts {
    pub display_ticks: u64,
    pub frame_arrivals: u64,
    pub timers: u64,
    /// Пробуждения по событию «GPU закончил» (не опрос по таймеру): отдача кадра кодеру и показа экрана сразу по готовности.
    pub gpu_completions: u64,
}

impl WakeReasonCounts {
    pub(crate) fn note(&mut self, reason: WakeReason) {
        match reason {
            WakeReason::DisplayTick => self.display_ticks += 1,
            WakeReason::FrameArrival => self.frame_arrivals += 1,
            WakeReason::Timer => self.timers += 1,
            WakeReason::GpuDone => self.gpu_completions += 1,
        }
    }
}

/// Самый длинный круг потока окна: сколько он длился и из каких стадий (чтобы причину долгого круга показал замер).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LongestIterationTiming {
    /// Длительность круга без сна на ящике без показа.
    pub total: std::time::Duration,
    /// Забор ящика и обработка событий.
    pub event_handling: std::time::Duration,
    /// Шаги видео в этом круге.
    pub video_steps: std::time::Duration,
    /// Сон на часах кадров в этом круге.
    pub vsync_wait: std::time::Duration,
    /// Кадр экрана.
    pub render_frame: std::time::Duration,
    /// `advance_stills`.
    pub advance_stills: std::time::Duration,
    /// Публикация статуса.
    pub publish: std::time::Duration,
    /// Номер круга в окне.
    pub iteration_number: u64,
}

/// CPU кадра экрана (уровень бэкенда, `AttachedDisplay::render_and_present`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayFrameCpuTiming {
    /// Сколько тиков дошло до кадра экрана (после проверки «цепочку надо пересоздать»).
    pub frames_started: u64,
    /// Сколько тиков пропущено подавлением `SuppressibleGpuWork::ScreenPresentation` (ни acquire, ни записи, ни показа).
    pub frames_display_suppressed: u64,
    /// Сколько тиков экран пропустил, потому что не оказался готов за короткий бюджет ожидания (слот кольца или
    /// картинка swapchain заняты), пока видеопуть взведён. Кадр экрана потерян, файл — нет: поток видео не ждёт экран.
    pub ticks_skipped_screen_busy: u64,
    /// Сколько тиков экран пропустил, потому что предыдущий кадр экрана сабмичен, а его показ ещё ждёт готовности GPU
    /// (`display_present = after_gpu_done`): новый кадр до отдачи показа не начинается. Файл не страдает.
    pub ticks_skipped_previous_present_pending: u64,
    /// Ожидание fence слота кольца кадров (`vkWaitForFences`): GPU ещё занят прошлым кадром этого слота.
    pub slot_fence_wait: DurationStats,
    /// `vkAcquireNextImageKHR` (отдельно от fence слота).
    pub acquire_image: DurationStats,
    /// Ожидание момента позднего захвата (`late_latch`).
    pub latch_wait: DurationStats,
    /// Построение UI-плана тика (`prepare_ui_tick`).
    pub ui_plan: DurationStats,
    /// Запись команд кадра экрана.
    pub record: DurationStats,
    /// `vkQueueSubmit2` кадра экрана.
    pub submit: DurationStats,
    /// `vkQueuePresentKHR` кадра экрана.
    pub queue_present: DurationStats,
    /// От сабмита кадра экрана до отдачи его показа (только при отложенном показе): сколько показ ждал GPU и
    /// пробуждения потока.
    pub submit_to_present: DurationStats,
    /// `render_and_present` бэкенда целиком.
    pub frame_total: DurationStats,
}

/// CPU шага видео.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoStepCpuTiming {
    /// Один шаг (`record_and_submit_step`) на CPU, включая подготовку кадра и запись команд.
    pub step: DurationStats,
    /// Сколько шагов принято в очередь GPU в этом окне.
    pub steps_submitted: u64,
    /// Сколько кадров камеры вытеснено переполнением очереди видоискателя (`EveryFrame`) в этом окне. Отдельная
    /// цифра рядом с `camera_lost`: семантика `camera_lost` не менялась (переполнение по-прежнему учитывается
    /// там вместе с потерями камеры перед выброшенными кадрами).
    pub queue_overflow_frames: u64,
}

/// Кодер: приём картинок и показ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderTiming {
    /// Попытки взять картинку кодера, закончившиеся успехом (`vkAcquireNextImageKHR` без ожидания).
    pub acquire_taken: DurationStats,
    /// Попытки взять картинку, закончившиеся «свободной нет» (`Busy`).
    pub acquire_no_free_image: DurationStats,
    /// `vkQueuePresentKHR` кодера (может ждать fence прошлой картинки внутри окна кодера).
    pub queue_present: DurationStats,
    /// Продвижение видеофото (`poll_still`) на пробуждении.
    pub poll_still: DurationStats,
    /// От прихода кадра камеры в хаб потока до принятого сабмита шага с его картинкой в кодер.
    pub arrival_to_submit: DurationStats,
    /// От прихода кадра камеры до `vkQueuePresentKHR` его картинки кодеру (настоящая «постановка в кодер»).
    pub arrival_to_present: DurationStats,
    /// Факты поверхности кодера (один раз при подключении; `None` — кодер не подключался с запуска).
    pub surface: Option<EncoderSurfaceFacts>,
    /// Подключение кодера по частям (последнее с запуска потока; `None` — кодер не подключался). Не сбрасывается окном.
    pub attach: Option<super::EncoderAttachTiming>,
}

/// Что поверхность кодера сообщила о себе при подключении.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSurfaceFacts {
    /// `minImageCount` поверхности.
    pub min_image_count: u32,
    /// `maxImageCount` поверхности; `0` — без верхней границы.
    pub max_image_count: u32,
    /// Сколько картинок swapchain реально выдал драйвер.
    pub granted_image_count: u32,
    /// Запрос, с которым выбрано число картинок.
    pub image_count_request: EncoderImageCount,
    /// Поверхность поддерживает `COLOR_ATTACHMENT` (без него кодер не подключился бы).
    pub supports_color_attachment: bool,
    /// Поверхность поддерживает `STORAGE` (запись compute-шейдером прямо в картинку кодера).
    pub supports_storage: bool,
    /// Поверхность поддерживает `TRANSFER_DST`.
    pub supports_transfer_dst: bool,
    /// Поверхность поддерживает `SAMPLED`.
    pub supports_sampled: bool,
    /// `supportedUsageFlags` как есть (битовая маска `VkImageUsageFlags`), чтобы не потерять остальные флаги.
    pub supported_usage_bits: u32,
    /// Запрошен ли у swapchain `STORAGE` и можно ли писать в его картинки из compute (с причиной отказа).
    pub direct_write: EncoderDirectWriteFacts,
}

impl EncoderSurfaceFacts {
    /// Сколько картинок приложение может держать захваченными одновременно (правило Vulkan:
    /// `выдано − minImageCount + 1`). Видеопуть держит две и более (кадр и дубль или заполнитель, кадр в полёте и резерв
    /// следующего шага): при `1` дубль и заполнитель на этой поверхности упрутся в `Busy`.
    pub const fn simultaneously_held_images(&self) -> u32 {
        self.granted_image_count
            .saturating_sub(self.min_image_count)
            .saturating_add(1)
    }

    /// Хватает ли поверхности картинок под запас продукта ([`crate::config::PRODUCT_ENCODER_IMAGE_RESERVE`]).
    /// `true` — не хватает (например, `maxImageCount` равен `minImageCount` и запас срезан): дубль фронталки и
    /// заполнитель перехода рядом с живым кадром на такой поверхности упрутся в `Busy`.
    pub fn lacks_product_image_reserve(&self) -> bool {
        let wanted = 1_u32.saturating_add(crate::config::PRODUCT_ENCODER_IMAGE_RESERVE);
        self.simultaneously_held_images() < wanted
    }
}

/// Итог проверки «можно ли писать готовый кадр прямо в картинки кодера» при подключении (причина — перечислением).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncoderDirectWriteFacts {
    /// Приёмник не сообщил (тестовые приёмники без настоящей поверхности).
    #[default]
    NotReported,
    /// Swapchain создан с `STORAGE`, формат допускает запись без формата: ISP может писать прямо.
    Available,
    /// Прямой записи нет; кадр идёт через картинку цепочки.
    Unavailable(EncoderDirectWriteBlocker),
}

impl EncoderDirectWriteFacts {
    /// Стабильное имя исхода для журнала и отчёта сценария.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotReported => "not_reported",
            Self::Available => "available",
            Self::Unavailable(blocker) => blocker.label(),
        }
    }
}

impl EncoderDirectWriteBlocker {
    /// Стабильное имя причины отсутствия прямой записи.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotRequested => "blocked_not_requested",
            Self::DeviceLacksWriteWithoutFormat => "blocked_device_lacks_write_without_format",
            Self::SurfaceLacksStorageUsage => "blocked_surface_lacks_storage_usage",
            Self::FormatLacksStorageImage => "blocked_format_lacks_storage_image",
            Self::FormatNotWritableWithoutFormat => "blocked_format_not_writable_without_format",
        }
    }
}

/// Почему прямой записи в картинки кодера нет (зеркало `gpu_vulkan::video_encoder_target::DirectWriteBlocker`
/// без привязки формата: отчёту нужна причина, а формат есть в `EncoderSurfaceFacts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderDirectWriteBlocker {
    /// Выключена переключателем замеров.
    NotRequested,
    /// На устройстве нет `shaderStorageImageWriteWithoutFormat`.
    DeviceLacksWriteWithoutFormat,
    /// Поверхность не перечисляет `STORAGE`.
    SurfaceLacksStorageUsage,
    /// У выбранного формата нет `STORAGE_IMAGE`.
    FormatLacksStorageImage,
    /// Формат не входит в список форматов, для которых допустима запись без формата.
    FormatNotWritableWithoutFormat,
}

/// GPU-время стадий шага видео. Точки — метки `vkCmdWriteTimestamp2` с остановкой на `ALL_COMMANDS`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoStepGpuTiming {
    /// Шумодав и выравнивание (от начала шага до начала прохода ISP).
    pub denoise_align: DurationStats,
    /// ISP и варп стабилизации (хвост видеоцепочки, включая запекание LUT, когда оно было в шаге).
    pub isp_warp: DurationStats,
    /// Композит кадра в картинку кодера (`record_compose_with_view`). Считается только в шагах, где копия в кодер
    /// была записана. Включает ожидание семафора acquire картинки (оно стоит на `COLOR_ATTACHMENT_OUTPUT`): это не
    /// чистая работа GPU. Копии ДО ISP (дубль фронталки, заполнитель) и работа второй камеры `Dual-Cam` попадают в
    /// отрезок «шумодав и выравнивание».
    pub encoder_compose: DurationStats,
    /// Шаг целиком (от первой до последней метки шага).
    pub step_total: DurationStats,
}

/// GPU-время кадра экрана (вторая сводка по окну рядом с накопительными `ViewfinderGpuTimes`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayFrameGpuTiming {
    /// Кадр экрана целиком (метки `frame-start` … последняя).
    pub frame_total: DurationStats,
    /// Компоновка на экран.
    pub compose: DurationStats,
    /// UI поверх компоновки (только кадры, где UI рисовался).
    pub ui: DurationStats,
}

/// Распределения: целочисленные и «возраст».
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoPathDistributions {
    /// Сколько шагов принято за пробуждение потока (любой повод: кадр камеры, срок опроса GPU, тик экрана): корзины `0, 1, 2, 3, 4 и больше`.
    pub steps_per_wake_thread_loop: [u64; 5],
    /// Сколько кадров лежало в очереди видоискателя на входе в пробуждение (оба вида): `0, 1, 2, 3 и больше`.
    pub queued_frames_at_wake: [u64; 4],
    /// Возраст кадра камеры в очереди на старте его шага: `Instant` шага минус `RawFrameLease::arrived_at`
    /// (пара одних и тех же часов; метка сенсора на другой шкале и включает экспозицию). Кадр, прошедший
    /// look-ahead стабилизатора, к шагу заведомо старше на глубину окна.
    pub frame_wait_at_step_start: DurationStats,
}

/// Применённые значения переключателей A/B (из конфига бэкенда: доказательство, что состояние действует).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoPathSwitchesStatus {
    /// Запрос числа картинок кодера.
    pub encoder_image_count: EncoderImageCount,
    /// Как кадр попадает в картинку кодера: прямая запись ISP или перенос (`video_path_ab.encoder_write`).
    pub encoder_write: EncoderWritePolicy,
    /// Размер превью прямого шага (политика из конфига; применённый размер — `VideoPathTiming::applied_preview`).
    pub preview_scale: PreviewScalePolicy,
    /// Когда кадр экрана отдаётся в `vkQueuePresentKHR` (`video_path_ab.display_present`).
    pub display_present: DisplayPresentTiming,
    /// Подавление работ GPU, заданное конфигом со старта (текущая маска — в `ViewfinderDiagnostics`).
    pub initial_gpu_work_suppression: GpuWorkSuppression,
}

/// Размер превью, который видеоцепочка реально выбрала при взводе (политика `fit_screen` решает от размера экрана).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppliedPreviewScale {
    /// Цепочка ещё не взводилась или прямых шагов нет (прямая запись выключена или недоступна).
    #[default]
    NotChosen,
    /// Превью размером с кадр файла.
    Full,
    /// Превью вдвое меньше по каждой стороне.
    Half,
}

impl AppliedPreviewScale {
    /// Стабильное имя для отчёта.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotChosen => "not_chosen",
            Self::Full => "full",
            Self::Half => "half",
        }
    }
}

/// Чем поток узнаёт, что GPU закончил работу видеопути (шаг, кадр экрана с отложенным показом).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuWakeMode {
    /// Пульт пробуждения не получен (тестовый стенд без потока рендера) или сессии камеры нет: событий нет.
    #[default]
    NotAttached,
    /// Служебный поток-ожидатель будит поток рендера по событию (`vkWaitSemaphores`): опроса по таймеру нет.
    Event,
    /// Запасной опрос по таймеру (`gpu_poll_interval_us`): поток-ожидатель не запустился.
    PollingWaiterNotStarted,
    /// Запасной опрос по таймеру: поток-ожидатель остановился на ошибке (потеря устройства).
    PollingWaiterStopped,
}

impl GpuWakeMode {
    /// Стабильное имя для отчёта.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotAttached => "not_attached",
            Self::Event => "event",
            Self::PollingWaiterNotStarted => "polling_waiter_not_started",
            Self::PollingWaiterStopped => "polling_waiter_stopped",
        }
    }

    /// Нужен ли запасной опрос завершения GPU по таймеру.
    pub const fn needs_polling(self) -> bool {
        !matches!(self, Self::Event)
    }
}

/// Часть раздела, которую даёт бэкенд (поток рендера добавляет окно и круг потока).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackendPathTiming {
    pub display_frame_cpu: DisplayFrameCpuTiming,
    pub video_step_cpu: VideoStepCpuTiming,
    pub encoder: EncoderTiming,
    pub video_step_gpu: VideoStepGpuTiming,
    pub display_frame_gpu: DisplayFrameGpuTiming,
    pub distributions: VideoPathDistributions,
    pub encoder_routes: EncoderRouteCounters,
    pub applied_preview: AppliedPreviewScale,
    /// Чем поток узнаёт о завершении работы GPU (событие или запасной опрос).
    pub gpu_wake: GpuWakeMode,
    pub switches: VideoPathSwitchesStatus,
}

impl BackendPathTiming {
    /// Часть бэкенда сразу после команды начала окна: все сводки и счётчики нулевые, а свойства, не зависящие от
    /// окна (применённые переключатели и факты поверхности кодера), сохраняются.
    #[must_use]
    pub fn reset_for_new_window(self) -> Self {
        Self {
            encoder: EncoderTiming {
                surface: self.encoder.surface,
                attach: self.encoder.attach,
                ..EncoderTiming::default()
            },
            switches: self.switches,
            applied_preview: self.applied_preview,
            gpu_wake: self.gpu_wake,
            ..Self::default()
        }
    }
}

/// Раздел статуса потока рендера: постоянный измеритель видеопути.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoPathTiming {
    /// Окно замера: номер и число итераций.
    pub window: MeasurementWindowStatus,
    /// CPU круга потока.
    pub loop_cpu: LoopCpuTiming,
    /// CPU кадра экрана.
    pub display_frame_cpu: DisplayFrameCpuTiming,
    /// CPU шага видео.
    pub video_step_cpu: VideoStepCpuTiming,
    /// Кодер: приём картинок, показ, факты поверхности.
    pub encoder: EncoderTiming,
    /// GPU стадий шага видео.
    pub video_step_gpu: VideoStepGpuTiming,
    /// GPU кадра экрана за окно.
    pub display_frame_gpu: DisplayFrameGpuTiming,
    /// Распределения.
    pub distributions: VideoPathDistributions,
    /// Маршруты кадра файла по принятым сабмитам шагов за окно (прямая запись или через картинку цепочки).
    pub encoder_routes: EncoderRouteCounters,
    /// Размер превью, выбранный при взводе видеопути.
    pub applied_preview: AppliedPreviewScale,
    /// Чем поток узнаёт о завершении работы GPU: событие или запасной опрос (с причиной).
    pub gpu_wake: GpuWakeMode,
    /// Применённые переключатели A/B.
    pub switches: VideoPathSwitchesStatus,
    /// Подсказка системе (ADPF) о работе шага видео: значение переключателя и состояние сессии. Состояние потока
    /// рендера, а не бэкенда: его ставит поток после сборки раздела (`adopt_backend_path_timing`), накопительно.
    pub performance_hint: VideoStepHintStatus,
}

impl VideoPathTiming {
    /// Собирает раздел из окна, круга потока и части бэкенда.
    pub fn from_parts(window: MeasurementWindowStatus, loop_cpu: LoopCpuTiming, backend: BackendPathTiming) -> Self {
        Self {
            window,
            loop_cpu,
            display_frame_cpu: backend.display_frame_cpu,
            video_step_cpu: backend.video_step_cpu,
            encoder: backend.encoder,
            video_step_gpu: backend.video_step_gpu,
            display_frame_gpu: backend.display_frame_gpu,
            distributions: backend.distributions,
            encoder_routes: backend.encoder_routes,
            applied_preview: backend.applied_preview,
            gpu_wake: backend.gpu_wake,
            switches: backend.switches,
            performance_hint: VideoStepHintStatus::default(),
        }
    }
}
