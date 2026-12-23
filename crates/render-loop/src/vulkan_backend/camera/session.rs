//! `CameraSession` — состояние показа кадров камеры одной surface и порядок одного кадра.
//!
//! Один кадр показа (`draw_and_present`):
//! 1. слот кольца выдан ⇒ сабмиты до прошлого сабмита слота завершены ([`SubmissionTracker`]) —
//!    отпускаем ставшие ненужными импорты, семафоры ожидания и лизинги, собираем итоги слота
//!    (время GPU, статистика AWB → [`AwbStatisticsFeed`]);
//! 2. решение о содержимом (`prepare`): рисовальщик ISP — новый кадр через ISP, перекомпоновка
//!    прежнего изображения видоискателя или чёрный; отладочная мозаика — как в сессии 05. Что именно ляжет на
//!    экран (живое изображение, удержанный последний кадр при смене потока или чёрный), решает машина
//!    непрерывности (`continuity`, склейка — `session/transition.rs`);
//! 3. запись команд (`record`) по плану владения ([`OwnershipPlan`]);
//! 4. сабмит через `present_with_sync`: ждём acquire-fence нового кадра (стадия `ALL_COMMANDS`,
//!    см. `PresentSync`), при необходимости экспортируем release-fence;
//! 5. по итогу сабмита [`LeaseLedger`] решает, кому отдать fence. Кадр ISP поглощается своим же
//!    сабмитом (приём, проход, возврат) — его fence и отдаётся камере; кадр мозаики ждёт сабмита,
//!    который его заменит.
//!
//! Стенд V4 (`headroom_bench`, выключен по умолчанию) живёт здесь же: его кадр записывается в
//! сабмит нового кадра ISP, его итоги собираются со слота, а объекты освобождаются по тем же
//! завершённым сериям, что импорты.
//!
//! Ошибки разведены: сабмит не принят (GPU кадр не читал — лизинг нового кадра возвращается как
//! нетронутый) и ошибка показа после принятого сабмита (GPU читал — возврат только по fence).

mod acquired;
mod answer_fate;
mod answer_ledger;
#[cfg(not(target_os = "android"))]
mod answer_pace;
mod camera_facing;
mod collect;
mod denoise;
mod denoise_journal;
mod dual_cam;
mod dual_cam_steps;
mod encoder_attach;
mod errors;
mod exposure_journal;
mod first_live_frame;
mod frame_plans;
mod journal_hooks;
mod prepare;
mod processing_journal;
mod record;
mod release;
mod scene;
mod scene_overflow;
mod scene_secondary;
mod shutdown;
mod slot;
#[cfg(not(target_os = "android"))]
mod step_answers;
mod step_cpu_stages;
mod still_feed;
mod tail_summary;
mod transition;
mod unchanged;
mod video_direct_steps;
mod video_encoder_steps;
mod video_filler_steps;
mod video_gone_stream_stop;
mod video_path;
mod video_pre_isp;
mod video_reference;
mod video_step_meter;
mod video_step_work_ledger;
mod video_steps;
mod video_teardown;

use camera_contract::flash::FrameLight;
use camera_contract::frame_passport::StreamPassport;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::raw_mosaic_preview::{MosaicPreviewParams, MosaicSource};
use gpu_vulkan::swapchain::{DisplayTarget, PresentRequest, PresentSync, SubmitProgress};
use gpu_vulkan::sync::{ExportableSemaphore, WaitSemaphore};
use isp_model::look::model::LookModelSettings;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{PreviewGridPlan, ViewfinderGeometry, ViewfinderIspConfig};
use raw_frame_stream::{RawFrameLease, ViewfinderFrames};
use shell_contract::time_source::SharedTimeSource;
use std::sync::Arc;

pub use self::acquired::{AcquiredFrame, FrameDisposition};
use self::errors::NewFrameError;
pub use self::errors::{CameraDrawError, CameraSessionError, CameraSessionFailure};
use self::record::FrameDecision;
use self::slot::SlotFrame;
use self::transition::TransitionFrame;
use self::unchanged::{FrameVerdict, UnchangedFrameGate};
use super::continuity::{Composed, ContinuityMachine};
use super::dual_cam::DualCamCoordinator;
use super::export_recovery::ExportRecovery;
use super::exposure::ExposureSlotFrame;
use super::exposure::{AutoExposureParts, ExposureRunner};
use super::gpu_done_wake::GpuDoneWake;
use super::headroom_bench::{BenchSubmit, HeadroomBenchParts, HeadroomBenchRunner, HeadroomFrame};
use super::isp_params::IspParamsCache;
use super::lease::{FrameChange, LeaseLedger};
use super::look_stops_publisher::LookStopsPublisher;
use super::ownership::OwnershipPlan;
use super::pipelines::CameraPipelines;
use super::pipelines::viewfinder_denoise::DenoiseFactsWish;
use super::settings::ViewfinderSettings;
use super::statistics_schedule::{StatisticsDecision, StatisticsSchedule};
use super::still::StillFeedRecorder;
use super::submissions::SubmissionTracker;
use super::ui_state::UiOverlayFrame;
use super::video_path::state::VideoPathController;
use super::video_path::step_ring::SlotPlan;
use super::video_path::switches::VideoPathSwitches;
use super::viewfinder_stats::ViewfinderStats;
use super::white_balance::{FramePlan, WhiteBalanceParts, WhiteBalanceRunner};
use super::{CameraFrameImporter, SharedImporterFactory, SubmissionSerial};
use crate::backend::FrameGpuTiming;
use crate::camera_diagnostics::CameraStreamDiagnostics;
use crate::config::{ContinuityConfig, UnchangedFrameConfig, ViewfinderToneConfig};
use crate::path_timing::DisplayFrameStage;
use crate::viewfinder::{AwbFrameIdentity, AwbStatisticsFeed, ViewfinderDiagnostics};

const LOG_TARGET: &str = "fasticamera::render::camera";

/// Что рисуем в этом кадре.
#[expect(
    clippy::large_enum_variant,
    reason = "IspNew собирается на стеке раз в кадр без лишней кучной аллокации на 60 к/с"
)]
enum Content {
    /// Отладочная мозаика кадра камеры (05).
    Mosaic {
        source: MosaicSource,
        params: MosaicPreviewParams,
    },
    /// Новый кадр через ISP видоискателя.
    IspNew {
        source: MosaicSource,
        geometry: ViewfinderGeometry,
        preview_plan: Option<PreviewGridPlan>,
        identity: AwbFrameIdentity,
        /// Чем освещён кадр (по его результату): светодиод не питает AE и AWB видоискателя.
        light: FrameLight,
        /// Решение AWB для кадра: белая, показ, нужна ли статистика.
        plan: FramePlan,
        /// Общее решение о статистике кадра (AWB + AE) и то, что нужно AE для замера слота.
        statistics: StatisticsDecision,
        exposure: Option<ExposureSlotFrame>,
        /// Тот же кадр через стенд V4 (`None` — стенд выключен или кадр мимо него).
        headroom: Option<HeadroomFrame>,
    },
    /// Прежнее изображение видоискателя без ISP и без импорта.
    Recompose,
    /// Чёрный кадр (потока нет или показывать нечего).
    Black,
}

/// Решение о содержимом кадра, принятое до записи команд.
struct Prepared {
    content: Content,
    change: FrameChange,
    /// Решение непрерывности кадра (сессия 13): `None` у отладочной мозаики — стенд замера без удержания.
    transition: Option<TransitionFrame>,
    /// Новый кадр, который читает этот сабмит (`Some` только при `Replace` и `Consume`).
    new_lease: Option<RawFrameLease>,
    /// Ожидание acquire-fence нового кадра (должно жить до конца сабмита на GPU).
    camera_wait: Option<WaitSemaphore>,
    /// Поток неактивен (для очистки кэша импортов).
    stream_inactive: bool,
}

/// Что записано в командный буфер (для счётчиков после сабмита).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recorded {
    /// Отладочная мозаика.
    Mosaic,
    /// Новый кадр: `processed` — ISP записан, `shown` — изображение скомпоновано на экран.
    IspNew { processed: bool, shown: bool },
    /// Перекомпоновка: `shown` — изображение скомпоновано (иначе чёрный).
    Recompose { shown: bool },
    /// Чёрный.
    Black,
}

/// Что сессия получает от бэкенда при создании.
pub struct CameraSessionParts<'a> {
    /// Видоискатель потока кадров.
    pub frames: Arc<ViewfinderFrames>,
    /// Видоискатель потока второй камеры (`Dual-Cam` PiP).
    pub secondary_frames: Option<Arc<ViewfinderFrames>>,
    /// Фабрика импортёра.
    pub make_importer: &'a SharedImporterFactory,
    /// Настройки ISP видоискателя (используются лениво для второй камеры в `Dual-Cam`).
    pub isp_config: ViewfinderIspConfig,
    /// Ёмкость истории показов.
    pub history_capacity: usize,
    /// Действующие настройки видоискателя.
    pub settings: ViewfinderSettings,
    /// Статистика видоискателя (вернётся в `CameraShutdown`).
    pub viewfinder: ViewfinderStats,
    /// Лента статистики AWB.
    pub awb_feed: AwbStatisticsFeed,
    /// Белая видоискателя: настройки и ящик указаний владельца белого.
    pub white_balance: WhiteBalanceParts,
    /// Наш AE: настройки и ящики движка (`None` — вендорский AE, подтяжки и предложений нет).
    pub auto_exposure: Option<AutoExposureParts>,
    /// Стенд V4: настройки конвейера, слоты кольца, включён ли.
    pub headroom: HeadroomBenchParts,
    /// Ручки тона видоискателя (`viewfinder.tone`, уже проверены при старте).
    pub tone: ViewfinderToneConfig,
    /// Модель вида картинки (`viewfinder.look_model`, уже проверена при старте).
    pub look_model: Arc<LookModelSettings>,
    /// Удержание последнего кадра при смене объектива (`viewfinder.continuity`, уже проверено при старте).
    pub continuity: ContinuityConfig,
    /// Пропуск тиков без изменений (`unchanged_frame`, уже проверено при старте).
    pub unchanged_frame: UnchangedFrameConfig,
    /// Слоты ресурсов проходов: показ и шаги видео (`headroom.frame_slots` = их сумма).
    pub slot_plan: SlotPlan,
    /// Пространство цвета и логический размер цели показа при создании: шаги видео до первого тика показа
    /// обрабатывают кадры под них (дальше их обновляет каждый тик).
    pub display_facts: (gpu_vulkan::swapchain::DisplayColorSpace, ash::vk::Extent2D),
    /// Переключатели A/B видеопути (`video_path_ab`): ожидание картинки кодера, момент её показа, предел шагов.
    pub video_path_switches: VideoPathSwitches,
    /// Часы порта: опрос очередей кадров, спаривание двух камер, видеофото и возраст кадров.
    pub time: SharedTimeSource,
    /// Обмен кадрами-эталонами RAW-сцены; `None` — их некому заказать.
    pub reference_frames: Option<crate::reference_frames::SharedReferenceExchange>,
}

/// Показ кадров камеры для одной surface.
pub struct CameraSession {
    frames: Arc<ViewfinderFrames>,
    importer: Box<dyn CameraFrameImporter>,
    ledger: LeaseLedger<RawFrameLease>,
    tracker: SubmissionTracker,
    export: ExportableSemaphore,
    recovery: ExportRecovery,
    /// Источник кадра отладочной мозаики на экране: его нужно вернуть камере в сабмите, который заменит
    /// кадр. Живёт в кэше импортов (ёмкость кэша заведомо больше числа кадров на руках у показа).
    displayed_source: Option<MosaicSource>,
    /// Семафоры ожидания acquire-fence: живут, пока GPU не закончит сабмит, который их ждёт.
    waits_in_flight: Vec<(SubmissionSerial, WaitSemaphore)>,
    stats: CameraStreamDiagnostics,
    history_capacity: usize,
    settings: ViewfinderSettings,
    params: IspParamsCache,
    /// Писатель доски упоров ручек теплоты и оттенка (решения 288, 293): после подготовки параметров кадра.
    look_stops: LookStopsPublisher,
    viewfinder: ViewfinderStats,
    awb_feed: AwbStatisticsFeed,
    /// Белая видоискателя (white-balance 01): какая белая идёт в ISP и показывать ли кадр.
    white: WhiteBalanceRunner,
    /// Наш AE (сессия 08a): остаточная подтяжка ISP, замер по статистике, предложения движку. `None` — выключен.
    exposure: Option<ExposureRunner>,
    /// Расписание статистики кадра на GPU: единственный владелец решения «считать ли её на этом кадре».
    statistics: StatisticsSchedule,
    /// В изображении видоискателя лежит актуальный кадр, его можно перекомпоновать. Сбрасывается
    /// чёрным кадром, остановкой потока, сменой рисовальщика и неудачей ISP.
    isp_image_shown: bool,
    /// Номер кадра камеры на последнем принятом кадре экрана (только ПК: подпись суммы кадра экрана).
    #[cfg(not(target_os = "android"))]
    screen_shown_sequence: Option<u64>,
    /// Чей кадр ISP записал в слот (для привязки статистики AWB); `None` — кадр слота не дошёл до GPU.
    slot_frames: Vec<Option<SlotFrame>>,
    /// Номер кадра потока, чьи команды записаны в слот (`None` — сабмита не было): по нему время
    /// кадра на GPU привязывается к кадру, когда метки слота собраны.
    slot_frame_indices: Vec<Option<u64>>,
    /// Чьи ответы видеокарты ждут кадра-получателя (`answers_taken`, «время железа»).
    answers: answer_ledger::AnswerLedger,
    /// Собранные времена кадров на GPU, ждущие потока рендера (`drain_frame_gpu_timings`).
    completed_gpu_timings: Vec<FrameGpuTiming>,
    /// Работа шагов видео для подсказки системе (ADPF): факты шага + время GPU (`drain_video_step_works`).
    video_step_works: video_step_work_ledger::VideoStepWorkLedger,
    /// Стенд «запас под видео» (V4).
    bench: HeadroomBenchRunner,
    /// Машина непрерывности картинки при смене потока (сессия 13) и её сроки.
    continuity: ContinuityMachine,
    continuity_config: ContinuityConfig,
    /// Лента для снимков (сессия 14): что лежало на экране и с какими параметрами обработан каждый кадр.
    still_feed: StillFeedRecorder,
    /// Планы по зуму принятых кадров видеоцепочки (чёткий/широкий; сессия `11a`, `P1b`).
    frame_plans: frame_plans::FramePlanBook,
    /// Поколение текущего потока камеры (обновляется при смене паспорта потока или уходе потока) и его паспорт.
    active_stream_passport: Option<Arc<StreamPassport>>,
    stream_generation: StreamGeneration,
    /// Решение «рисовать ли тик» и эталон сравнения — последний кадр, принятый очередью показа (решение 214).
    unchanged: UnchangedFrameGate,
    /// Видеопуть D1: снят с взвода / взведён / запись (владелец — `video_path::state`).
    video_path: VideoPathController,
    /// Граница RAW-сцены (sim-04): когда рендер начинает память алгоритмов заново. Живёт в сессии, а не в видеопути:
    /// сцена переживает перевзвод пути не должна (снятие взвода во время сцены её обрывает).
    scene: super::scene_boundary::SceneBoundaryTracker,
    /// Кадры-эталоны (FR124): буферы и копии, летящие на видеокарте.
    reference: super::reference_capture::ReferenceCapture,
    /// Уход потока, замеченный шагом видео, ждёт ближайшего тика показа (там начинается удержание).
    video_stream_went_inactive: bool,
    /// Пространство цвета и логический размер экрана для шагов видео (последний тик показа).
    step_display: (gpu_vulkan::swapchain::DisplayColorSpace, ash::vk::Extent2D),
    dual_cam: DualCamCoordinator,
    /// Слоты ресурсов проходов: показ и шаги видео.
    slot_plan: SlotPlan,
    /// Событие «GPU закончил» для шагов видео и кадра экрана с отложенным показом (пульт потока подключает бэкенд).
    gpu_done: GpuDoneWake,
    /// Часы порта (см. [`CameraSessionParts::time`]).
    time: SharedTimeSource,
    context: GpuContext,
}

impl CameraSession {
    /// Подключает пульт потока: запускает ожидатель завершений GPU (событие вместо опроса), режим виден в статусе.
    pub fn attach_render_wake(&mut self, wake: crate::thread::RenderWake) {
        self.gpu_done = GpuDoneWake::attach(&self.context, wake);
        self.viewfinder.path_timing().note_gpu_wake_mode(self.gpu_done.mode());
    }

    /// Создаёт сессию: импортёр (по фабрике бэкенда) и экспортируемый семафор.
    /// Ошибка возвращает статистику видоискателя владельцу.
    pub fn new(context: &GpuContext, parts: CameraSessionParts<'_>) -> Result<Self, Box<CameraSessionFailure>> {
        let CameraSessionParts {
            frames,
            secondary_frames,
            make_importer,
            isp_config,
            history_capacity,
            settings,
            viewfinder,
            awb_feed,
            white_balance,
            auto_exposure,
            headroom,
            tone,
            look_model,
            continuity,
            unchanged_frame,
            slot_plan,
            display_facts,
            video_path_switches,
            time,
            reference_frames,
        } = parts;
        let importer = match make_importer.make(context) {
            Ok(importer) => importer,
            Err(error) => {
                return Err(Box::new(CameraSessionFailure {
                    error: CameraSessionError::Importer(error),
                    viewfinder,
                }));
            }
        };
        // Доска упоров едет в связке белой; клон берём до того, как раннер заберёт связку.
        let look_stops = LookStopsPublisher::new(white_balance.links.look_white_stops.clone());
        let white = match WhiteBalanceRunner::new(white_balance) {
            Ok(white) => white,
            Err(error) => {
                return Err(Box::new(CameraSessionFailure {
                    error: CameraSessionError::WhiteBalance(error),
                    viewfinder,
                }));
            }
        };
        let exposure = match auto_exposure
            .map(|parts| ExposureRunner::new(parts, IspParamsCache::base_scene_middle_gray()))
            .transpose()
        {
            Ok(exposure) => exposure,
            Err(error) => {
                return Err(Box::new(CameraSessionFailure {
                    error: CameraSessionError::AutoExposure(error),
                    viewfinder,
                }));
            }
        };
        // Период статистики — из настроек видоискателя (старт — конфиг, дальше команда `SetStatisticsPeriod`): так
        // пересозданная сессия продолжает с тем периодом, который выбрал человек.
        let statistics_period = settings.statistics_period;
        let export = match ExportableSemaphore::new(context) {
            Ok(export) => export,
            Err(error) => {
                return Err(Box::new(CameraSessionFailure {
                    error: CameraSessionError::ExportSemaphore(error),
                    viewfinder,
                }));
            }
        };
        // Вид действует с первого кадра: стартовые значения лежат в настройках, которые собрал бэкенд.
        let dual_cam = match DualCamCoordinator::new(
            context,
            secondary_frames,
            make_importer,
            isp_config,
            headroom.frame_slots,
            tone,
            Arc::clone(&look_model),
            Arc::clone(&settings.look),
            settings.tone_base,
            settings.lens_shading,
            settings.dual_cam,
            Arc::clone(&time),
        ) {
            Ok(dc) => dc,
            Err(error) => {
                return Err(Box::new(CameraSessionFailure {
                    error: CameraSessionError::Importer(*error),
                    viewfinder,
                }));
            }
        };
        let params = IspParamsCache::default()
            .with_tone(tone)
            // Как вид и основа: стартовое значение лежит в настройках (их меняет команда `SetLensShading`), поэтому
            // пересозданная сессия не откатывается к конфигу.
            .with_lens_shading(settings.lens_shading)
            .with_look_model(look_model)
            .with_look(Arc::clone(&settings.look))
            .with_tone_base_model(settings.tone_base);
        Ok(Self {
            frames,
            importer,
            ledger: LeaseLedger::default(),
            tracker: SubmissionTracker::new(),
            export,
            recovery: ExportRecovery::new(),
            displayed_source: None,
            waits_in_flight: Vec::new(),
            stats: CameraStreamDiagnostics::default(),
            history_capacity,
            settings,
            params,
            look_stops,
            viewfinder,
            awb_feed,
            white,
            exposure,
            statistics: StatisticsSchedule::new(statistics_period),
            isp_image_shown: false,
            #[cfg(not(target_os = "android"))]
            screen_shown_sequence: None,
            slot_frames: Vec::new(),
            slot_frame_indices: Vec::new(),
            answers: answer_ledger::AnswerLedger::default(),
            completed_gpu_timings: Vec::new(),
            video_step_works: video_step_work_ledger::VideoStepWorkLedger::default(),
            bench: HeadroomBenchRunner::new(context, headroom),
            continuity: ContinuityMachine::new(continuity),
            continuity_config: continuity,
            still_feed: StillFeedRecorder::default(),
            frame_plans: frame_plans::FramePlanBook::default(),
            active_stream_passport: None,
            stream_generation: StreamGeneration(0),
            unchanged: UnchangedFrameGate::new(unchanged_frame),
            video_path: VideoPathController::with_switches(video_path_switches),
            scene: super::scene_boundary::SceneBoundaryTracker::default(),
            reference: super::reference_capture::ReferenceCapture::new(reference_frames),
            video_stream_went_inactive: false,
            step_display: display_facts,
            dual_cam,
            slot_plan,
            gpu_done: GpuDoneWake::not_attached(),
            time,
            context: context.clone(),
        })
    }

    /// Снимок счётчиков с актуальными данными кэша импортов.
    pub fn diagnostics(&self) -> CameraStreamDiagnostics {
        let cache = self.importer.cache_counters();
        CameraStreamDiagnostics {
            export_semaphore_recreate_failures: self.recovery.recreate_failures(),
            import_cache_hits: cache.hits,
            import_cache_misses: cache.misses,
            import_cache_reimports: cache.reimports,
            dual_cam: self.dual_cam.diagnostics(),
            ..self.stats.clone()
        }
    }

    /// Снимок диагностики видоискателя.
    pub fn viewfinder_diagnostics(&mut self) -> ViewfinderDiagnostics {
        let mut diagnostics =
            self.viewfinder
                .snapshot(&self.settings, self.bench.live_state(), self.white.diagnostics());
        // Вид берётся из кэша параметров, а не из копии настроек: так диагностика показывает то, под что реально
        // считаются параметры кадра, и потерянная пересылка вида в кэш не прячется.
        diagnostics.look = Arc::new(self.params.look().clone());
        diagnostics.tone_base = self.params.tone_base_model();
        diagnostics.auto_exposure = self.exposure.as_ref().map(ExposureRunner::diagnostics);
        // Расписание статистики имеет смысл, пока у неё есть потребитель (AE): без него стадия не считается.
        diagnostics.statistics = self.exposure.is_some().then(|| self.statistics.diagnostics());
        diagnostics.continuity.holding = self.continuity.is_holding();
        diagnostics
    }

    /// Новые настройки (после команды). Смена рисовальщика сбрасывает «изображение актуально»:
    /// после мозаики изображение видоискателя устарело, до нового кадра — чёрный.
    pub fn apply_settings(&mut self, settings: ViewfinderSettings) {
        // Принятая команда могла изменить пиксели экрана: нарисованный до неё кадр эталоном больше не служит.
        self.unchanged.note_scene_changed();
        if settings.painter != self.settings.painter {
            self.isp_image_shown = false;
        }
        if settings.headroom != self.settings.headroom {
            self.bench.set_mode(settings.headroom, self.viewfinder.headroom_mut());
        }
        if settings.look != self.settings.look {
            // Смена значений вида: параметры пересчитаются на следующем кадре (ключ кэша содержит вид).
            self.params.set_look(Arc::clone(&settings.look));
        }
        if settings.tone_base != self.settings.tone_base {
            // Смена модели основы: параметры пересчитаются на следующем кадре (основа входит в ключ кэша),
            // нужный вариант шейдера уже заготовлен — паузы нет.
            self.params.set_tone_base(settings.tone_base);
        }
        if settings.statistics_period != self.settings.statistics_period {
            // Период замера сменился: расписание статистики подхватывает его на ближайшем кадре, счётчик не сбрасывается.
            self.statistics.set_period(settings.statistics_period);
            // Журнал: смена частоты замера реально применена (действие основы `metering_period`).
            self.viewfinder
                .journal()
                .note_metering_period_applied(settings.statistics_period);
        }
        if settings.lens_shading != self.settings.lens_shading {
            // Смена коррекции виньетирования: параметры пересчитаются на следующем кадре (управление входит в ключ
            // кэша), подсказки кадров остаются.
            self.params.set_lens_shading(settings.lens_shading);
        }
        self.settings = settings;
        self.sync_dual_cam_settings();
    }

    /// Подавлен ли показ экрана замером A/B (`SuppressibleGpuWork::ScreenPresentation`): решает владелец настроек.
    pub fn screen_presentation_suppressed(&self) -> bool {
        self.settings
            .gpu_work_suppression
            .suppresses(crate::viewfinder::SuppressibleGpuWork::ScreenPresentation)
    }

    /// Рисует и показывает один кадр или пропускает тик. Выданная картинка будет показана в любом случае (при ошибке
    /// записи — через сброс неотрисованного кадра), КРОМЕ тика, пропущенного как «ничего не изменилось»
    /// ([`FrameDisposition::SkippedUnchanged`]): там картинка возвращается владельцу нетронутой. `frame_index` — номер
    /// кадра потока рендера (по нему позже выдаётся время кадра на GPU). `ui` — UI-проход кадра.
    pub fn draw_and_present(
        &mut self,
        display: &mut DisplayTarget,
        pipelines: &mut CameraPipelines,
        acquired: AcquiredFrame,
        request: PresentRequest,
        frame_index: u64,
        ui: &mut UiOverlayFrame<'_>,
    ) -> Result<FrameDisposition, CameraDrawError> {
        let (frame, slot_already_collected) = match acquired {
            AcquiredFrame::Fresh(frame) => (frame, false),
            AcquiredFrame::HeldFromSkippedTick(frame) => (frame, true),
        };
        let slot = frame.ring_slot();
        // Видеофото из записи двигается и на тике показа (шаги видео могут не получить кадров, а тик — идти).
        self.poll_video_still_measured(pipelines);
        // Сцена кончилась, а шагов видео может больше не быть: буферы эталонов отпускает тик показа.
        self.reference.follow_exchange();
        // 1. Слот свободен: GPU закончил его прошлый сабмит и все до него. Придержанная картинка этот шаг уже прошла
        // (итоги слота выдаются один раз).
        if !slot_already_collected {
            let completed = self.tracker.note_slot_acquired(slot);
            self.retire_completed_work(completed);
            self.collect_slot(pipelines, slot, Some(&mut *ui.state));
            // Метки слота собраны: следующий сабмит в слот (если будет) назначит ему новый кадр.
            self.note_slot_frame_index(slot, None);
        }
        let serial = self.tracker.next_serial();
        self.viewfinder.note_display_color_space(frame.display_color_space());

        // 2. Что показывать.
        let now = ui.present_time;
        let physical_target = frame.pattern_target().extent;
        let logical_size = super::placement::logical_target_size(
            super::placement::PlaneSize {
                width: physical_target.width,
                height: physical_target.height,
            },
            frame.transform().quarter_turns().unwrap_or(0),
        );
        let display_logical = ash::vk::Extent2D {
            width: logical_size.width,
            height: logical_size.height,
        };
        // Шаги видео обрабатывают кадры с теми же охватом и размером экрана, что тик показа.
        self.step_display = (frame.display_color_space(), display_logical);
        let prepared = self.prepare_content(serial, frame.display_color_space(), display_logical, now);
        let prepared_secondary = self.prepare_dual_cam_tick(serial, frame.display_color_space());
        // 2а. UI тика и решение «рисовать ли»: источник UI спрашивается на КАЖДОМ тике (его контракт), в том числе на
        // пропускаемом; пропуск возможен, только если ничего не изменилось с последнего принятого показа.
        let ui_plan_started = std::time::Instant::now();
        let ui_tick = self.prepare_ui_tick(pipelines, &frame, ui, &prepared);
        self.viewfinder
            .path_timing()
            .record_display_stage_since(DisplayFrameStage::UiPlan, ui_plan_started);
        if self.judge_tick(&prepared, prepared_secondary.has_new_frame(), &ui_tick) == FrameVerdict::Skip {
            self.dual_cam.release_unused_before_submit(prepared_secondary);
            // Нового кадра камеры нет, удержания нет: возвращать и фиксировать нечего (`classify_tick`).
            return Ok(FrameDisposition::SkippedUnchanged(frame));
        }
        self.record_dual_cam_before_display(pipelines, &frame, &prepared, &prepared_secondary, now);
        let Prepared {
            content,
            change,
            new_lease,
            camera_wait,
            stream_inactive,
            transition,
        } = prepared;
        if stream_inactive {
            pipelines.note_stream_inactive();
            self.release_imports_when_gpu_is_done();
        }
        self.sync_and_prepare_denoise(pipelines, &content, new_lease.as_ref());

        // 3. Запись команд.
        let plan = OwnershipPlan::for_change(change, self.displayed_source.is_some());
        let record_started = std::time::Instant::now();
        let recording = self.record_content(
            pipelines,
            &frame,
            &FrameDecision {
                content: &content,
                ownership: plan,
                transition: transition.as_ref(),
                ui_tick: &ui_tick,
            },
            serial,
            ui,
        );
        self.viewfinder
            .path_timing()
            .record_display_stage_since(DisplayFrameStage::Record, record_started);
        let (recorded, composed, ui_complete) = match recording {
            Ok(recorded) => (recorded.recorded, recorded.composed, recorded.ui_complete),
            Err(error) => {
                // Что на экране после оборванной записи, неизвестно.
                self.unchanged.invalidate();
                // Удержание могло начаться до сбоя записи (картинка уже отцеплена): машина узнаёт, что на экране
                // ничего нет (чёрный не принятого кадра).
                if let Some(transition) = &transition {
                    self.commit_transition(pipelines, now, transition, Composed::Black, false);
                }
                // Мозаика и чёрный проверяют всё до записи команд: новый кадр GPU не касался.
                if let Some(lease) = new_lease {
                    lease.release_unused();
                }
                self.dual_cam.release_unused_before_submit(prepared_secondary);
                pipelines.stage_display_pip(None);
                let abandoned = display.present_with_sync(frame, PresentRequest::default(), &PresentSync::none());
                if abandoned.submit == SubmitProgress::Submitted {
                    // Время такого сабмита — не время кадра видоискателя: к кадру не привязываем.
                    self.tracker.note_submitted(slot, serial);
                }
                return Err(CameraDrawError::Record(error));
            }
        };

        // 4. Сабмит и показ.
        // Машина узнаёт, что реально записано: состояние удержания и владение удержанной картинкой меняются
        // здесь, до сабмита (картинка отцеплена командой записи), а метки и счётчики — только для принятых кадров.
        let processed = matches!(recorded, Recorded::IspNew { processed: true, .. });
        let committed = transition.as_ref().map(|transition| {
            (
                transition,
                self.commit_transition(pipelines, now, transition, composed, processed),
            )
        });
        let wants_release_fence = (self.ledger.needs_release_fence(change)
            || self.dual_cam.needs_release_fence(&prepared_secondary))
            && self.recovery.can_export();
        let mut sync = PresentSync::none();
        if let Some(wait) = &camera_wait {
            sync = sync.wait_for_camera_acquire(wait);
        }
        if let Some(sec_wait) = prepared_secondary.wait_semaphore() {
            sync = sync.wait_for_secondary_camera_acquire(sec_wait);
        }
        if wants_release_fence {
            sync = sync.export_release_after_submit(&self.export);
        }
        // Отложенный показ отдаётся по событию «кадр готов»: кадр сигналит общий timeline.
        let completion_signal = self.gpu_done.signal_for_screen_frame(request.timing);
        if let Some(signal) = completion_signal {
            sync = sync.signal_completion_on(signal.timeline, signal.value);
        }
        let synced = display.present_with_sync(frame, request, &sync);
        if let Some(signal) = completion_signal
            && synced.submit == SubmitProgress::Submitted
        {
            self.gpu_done.note_submitted(signal);
        }
        let gpu_vulkan::swapchain::SyncedPresent {
            submit,
            release_signal,
            outcome,
        } = synced;
        // Токен экспорта потребляем сразу: так заимствование `self.export` кончается до правки полей.
        let exported = release_signal.map(gpu_vulkan::sync::PendingReleaseSignal::export);

        // 5. Итог сабмита.
        match submit {
            SubmitProgress::NotSubmitted => {
                self.unchanged.invalidate();
                // GPU кадра не читал: новый лизинг возвращается нетронутым, семафор ожидания не нужен.
                if let Some(lease) = new_lease {
                    lease.release_unused();
                }
                drop(camera_wait);
                // Записанная, но не выполненная работа UI (загрузки картинок) должна быть забыта: иначе
                // следующий кадр возьмёт из кэша текстуру, в которую копия не легла (14g).
                if let Err(error) = pipelines.note_frame_not_submitted(slot) {
                    tracing::warn!(target: LOG_TARGET, %error, slot, "рендер UI не принял отказ отправки кадра");
                }
                self.note_denoise_not_submitted(pipelines);
                self.bench
                    .finish_frame(slot, BenchSubmit::NotSubmitted, self.viewfinder.headroom_mut());
                self.note_slot_frame(slot, None);
                self.isp_image_shown = false;
                self.dual_cam.on_submit_not_submitted(slot, prepared_secondary);
                FrameDisposition::of_present(outcome)
            }
            SubmitProgress::Submitted => {
                if pipelines.take_pip_composed_flag() {
                    self.dual_cam.note_display_pip_composed();
                }
                self.tracker.note_submitted(slot, serial);
                self.note_slot_frame_index(slot, Some(frame_index));
                if let Some(wait) = camera_wait {
                    self.waits_in_flight.push((serial, wait));
                }
                self.note_submitted_content(&content, recorded, change, new_lease.as_ref(), &outcome);
                self.note_still_present(&content, recorded, composed, new_lease.as_ref(), &outcome);
                self.journal_note_screen_present(pipelines, &content, recorded, composed, &outcome);
                self.note_submitted_viewfinder(slot, &content, recorded);
                // Видоискатель не идёт при взведённом видео, а журнал пишет только запись видео: итог шумодава не нужен.
                pipelines.finish_denoise_submitted(slot, self.viewfinder.denoise_mut(), DenoiseFactsWish::NotWanted);
                if let Some((transition, report)) = committed {
                    let replaced_by_held = processed && composed == Composed::Held;
                    self.note_transition_presented(now, transition, report, replaced_by_held);
                }
                self.bench
                    .finish_frame(slot, BenchSubmit::Submitted(serial), self.viewfinder.headroom_mut());
                self.displayed_source = match (change, &content) {
                    (FrameChange::Replace, Content::Mosaic { source, .. }) => Some(*source),
                    (FrameChange::Clear | FrameChange::Consume, _) => None,
                    _ => self.displayed_source,
                };
                self.ledger.commit_submitted(change, new_lease, serial);
                self.dual_cam.on_submit_succeeded(prepared_secondary, serial);
                if let Some(export_result) = exported {
                    self.finish_release_export(export_result, serial);
                }
                self.note_frame_sent(ui_tick, composed, ui_complete, &outcome);
                FrameDisposition::of_present(outcome)
            }
        }
    }
}
