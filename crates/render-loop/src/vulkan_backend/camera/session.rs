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
mod collect;
mod denoise;
mod prepare;
mod record;
mod shutdown;
mod slot;
mod still_feed;
mod transition;
mod unchanged;
mod video_probe;

use camera_contract::flash::FrameLight;
use camera_contract::frame_passport::StreamPassport;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::raw_mosaic_preview::{MosaicPreviewParams, MosaicSource};
use gpu_vulkan::swapchain::{
    DisplayTarget, PresentOutcome as GpuPresentOutcome, PresentRequest, PresentSync, SubmitProgress, SwapchainError,
    SyncedPresent,
};
use gpu_vulkan::sync::{ExportableSemaphore, GpuReleaseFence, WaitSemaphore};
use isp_model::look::model::LookModelSettings;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{PreviewGridPlan, ViewfinderGeometry};
use raw_frame_stream::{RawFrameLease, ViewfinderFrames};
use std::num::NonZeroU32;
use std::sync::Arc;

pub use self::acquired::{AcquiredFrame, FrameDisposition};
use self::record::FrameDecision;
use self::slot::SlotFrame;
use self::transition::TransitionFrame;
use self::unchanged::{FrameVerdict, UnchangedFrameGate};
use super::continuity::{Composed, ContinuityMachine};
use super::export_recovery::{ExportRecovery, RecoveryStep};
use super::exposure::ExposureSlotFrame;
use super::exposure::{AutoExposureParts, AutoExposureSetupError, ExposureRunner};
use super::headroom_bench::{BenchSubmit, HeadroomBenchParts, HeadroomBenchRunner, HeadroomFrame};
use super::isp_params::IspParamsCache;
use super::lease::{FrameChange, LeaseLedger};
use super::look_stops_publisher::LookStopsPublisher;
use super::ownership::OwnershipPlan;
use super::pipelines::{CameraPipelines, IspPresentation};
use super::settings::ViewfinderSettings;
use super::statistics_schedule::{StatisticsDecision, StatisticsSchedule};
use super::still::StillFeedRecorder;
use super::submissions::SubmissionTracker;
use super::ui_state::UiOverlayFrame;
use super::video_probe::VideoProbeController;
use super::viewfinder_stats::ViewfinderStats;
use super::white_balance::{FramePlan, WhiteBalanceParts, WhiteBalanceRunner};
use super::{CameraFrameImporter, CameraImportError, SharedImporterFactory, SubmissionSerial};
use crate::backend::FrameGpuTiming;
use crate::camera_diagnostics::{CameraStreamDiagnostics, PresentedCameraFrame};
use crate::config::{ContinuityConfig, UnchangedFrameConfig, ViewfinderToneConfig};
use crate::viewfinder::{AwbFrameIdentity, AwbStatisticsFeed, ViewfinderDiagnostics};

const LOG_TARGET: &str = "fasticamera::render::camera";

/// Почему кадр камеры не нарисован.
#[derive(Debug)]
pub enum CameraDrawError {
    /// Не удалось записать отладочную мозаику или чёрный кадр (проверка до записи команд).
    Record(GpuError),
    /// Ошибка показа/сабмита цели.
    Swapchain(SwapchainError),
}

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
    /// Фабрика импортёра.
    pub make_importer: &'a SharedImporterFactory,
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
    /// Установившийся период статистики кадра (`viewfinder.auto_exposure.statistics_every_n_frames`, 1 — на каждом).
    pub statistics_every_n_frames: u32,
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
    /// Чей кадр ISP записал в слот (для привязки статистики AWB); `None` — кадр слота не дошёл до GPU.
    slot_frames: Vec<Option<SlotFrame>>,
    /// Номер кадра потока, чьи команды записаны в слот (`None` — сабмита не было): по нему время
    /// кадра на GPU привязывается к кадру, когда метки слота собраны.
    slot_frame_indices: Vec<Option<u64>>,
    /// Собранные времена кадров на GPU, ждущие потока рендера (`drain_frame_gpu_timings`).
    completed_gpu_timings: Vec<FrameGpuTiming>,
    /// Стенд «запас под видео» (V4).
    bench: HeadroomBenchRunner,
    /// Машина непрерывности картинки при смене потока (сессия 13) и её сроки.
    continuity: ContinuityMachine,
    continuity_config: ContinuityConfig,
    /// Лента для снимков (сессия 14): что лежало на экране и с какими параметрами обработан каждый кадр.
    still_feed: StillFeedRecorder,
    /// Поколение текущего потока камеры (обновляется при смене паспорта потока или уходе потока) и его паспорт.
    active_stream_passport: Option<Arc<StreamPassport>>,
    stream_generation: StreamGeneration,
    /// Решение «рисовать ли тик» и эталон сравнения — последний кадр, принятый очередью показа (решение 214).
    unchanged: UnchangedFrameGate,
    video_probe: VideoProbeController,
    frame_slots: usize,
    context: GpuContext,
}

impl CameraSession {
    /// Создаёт сессию: импортёр (по фабрике бэкенда) и экспортируемый семафор.
    /// Ошибка возвращает статистику видоискателя владельцу.
    pub fn new(context: &GpuContext, parts: CameraSessionParts<'_>) -> Result<Self, Box<CameraSessionFailure>> {
        let CameraSessionParts {
            frames,
            make_importer,
            history_capacity,
            settings,
            viewfinder,
            awb_feed,
            white_balance,
            auto_exposure,
            statistics_every_n_frames,
            headroom,
            tone,
            look_model,
            continuity,
            unchanged_frame,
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
        let Some(statistics_period) = NonZeroU32::new(statistics_every_n_frames) else {
            return Err(Box::new(CameraSessionFailure {
                error: CameraSessionError::StatisticsPeriod,
                viewfinder,
            }));
        };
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
            slot_frames: Vec::new(),
            slot_frame_indices: Vec::new(),
            completed_gpu_timings: Vec::new(),
            bench: HeadroomBenchRunner::new(context, headroom),
            continuity: ContinuityMachine::new(continuity),
            continuity_config: continuity,
            still_feed: StillFeedRecorder::default(),
            active_stream_passport: None,
            stream_generation: StreamGeneration(0),
            unchanged: UnchangedFrameGate::new(unchanged_frame),
            video_probe: VideoProbeController::default(),
            frame_slots: headroom.frame_slots,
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
        if settings.lens_shading != self.settings.lens_shading {
            // Смена коррекции виньетирования: параметры пересчитаются на следующем кадре (управление входит в ключ
            // кэша), подсказки кадров остаются.
            self.params.set_lens_shading(settings.lens_shading);
        }
        self.settings = settings;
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
        // 1. Слот свободен: GPU закончил его прошлый сабмит и все до него. Придержанная картинка этот шаг уже прошла
        // (итоги слота выдаются один раз).
        if !slot_already_collected {
            let completed = self.tracker.note_slot_acquired(slot);
            self.retire_completed_work(completed);
            self.collect_slot(pipelines, slot, ui.state);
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
        let prepared = self.prepare_content(serial, frame.display_color_space(), display_logical, now);
        // 2а. UI тика и решение «рисовать ли»: источник UI спрашивается на КАЖДОМ тике (его контракт), в том числе на
        // пропускаемом; пропуск возможен, только если ничего не изменилось с последнего принятого показа.
        let ui_tick = self.prepare_ui_tick(pipelines, &frame, ui, &prepared);
        if self.judge_tick(&prepared, &ui_tick, now) == FrameVerdict::Skip {
            // Нового кадра камеры нет, удержания нет: возвращать и фиксировать нечего (`classify_tick`).
            return Ok(FrameDisposition::SkippedUnchanged(frame));
        }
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
        let (recorded, composed, ui_complete) = match self.record_content(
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
        ) {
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
        let pending_video_probe =
            self.try_record_video_probe(frame.command_buffer(), slot, pipelines, now, &content, processed);
        let wants_release_fence = self.ledger.needs_release_fence(change) && self.recovery.can_export();
        let mut sync = PresentSync::none();
        if let Some(wait) = &camera_wait {
            sync = sync.wait_for_camera_acquire(wait);
        }
        if wants_release_fence {
            sync = sync.export_release_after_submit(&self.export);
        }
        if let Some(pending) = &pending_video_probe {
            sync = sync
                .wait_extra_semaphore(
                    pending.acquired.acquire_semaphore,
                    ash::vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                )
                .signal_extra_semaphore(
                    pending.acquired.render_finished_semaphore,
                    ash::vk::PipelineStageFlags2::ALL_COMMANDS,
                );
        }
        let synced = display.present_with_sync(frame, request, &sync);
        let SyncedPresent {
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
                self.finish_video_probe_not_submitted(pending_video_probe);
                FrameDisposition::of_present(outcome)
            }
            SubmitProgress::Submitted => {
                self.finish_video_probe_submitted(pending_video_probe);
                self.tracker.note_submitted(slot, serial);
                self.note_slot_frame_index(slot, Some(frame_index));
                if let Some(wait) = camera_wait {
                    self.waits_in_flight.push((serial, wait));
                }
                self.note_submitted_content(&content, recorded, change, new_lease.as_ref(), &outcome);
                self.note_still_present(&content, recorded, composed, new_lease.as_ref(), &outcome);
                self.note_submitted_viewfinder(slot, &content, recorded);
                pipelines.finish_denoise_submitted(slot, self.viewfinder.denoise_mut());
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
                if let Some(export_result) = exported {
                    self.finish_release_export(export_result, serial);
                }
                self.note_frame_sent(ui_tick, composed, ui_complete, &outcome);
                FrameDisposition::of_present(outcome)
            }
        }
    }

    /// Завершены сабмиты до `completed`: импорты, семафоры ожидания и лизинги, ждущие завершения своей
    /// серии, освобождаются (без ожиданий GPU); залипший семафор экспорта заменяется, если пора.
    fn retire_completed_work(&mut self, completed: SubmissionSerial) {
        self.importer.retire_completed(completed);
        self.waits_in_flight.retain(|(serial, _)| *serial > completed);
        self.stats.leases_released_by_completion += self.ledger.release_retiring_completed(completed) as u64;
        self.bench.retire_completed(completed, self.viewfinder.headroom_mut());
        self.maintain_export_semaphore(completed);
    }

    /// Счётчики видоискателя и «изображение актуально» по итогу принятого сабмита.
    fn note_submitted_viewfinder(&mut self, slot: usize, content: &Content, recorded: Recorded) {
        let luminance = self.params.current().map_or(
            isp_model::exposure::LuminanceWeights::new(0.2126, 0.7152, 0.0722),
            |params| params.scene_luminance_weights(),
        );
        let slot_frame = match (content, recorded) {
            (
                Content::IspNew {
                    identity,
                    light,
                    statistics,
                    exposure,
                    ..
                },
                Recorded::IspNew { processed: true, .. },
            ) => Some(SlotFrame {
                identity: *identity,
                light: *light,
                luminance,
                statistics: *statistics,
                exposure: *exposure,
            }),
            _ => None,
        };
        self.note_slot_frame(slot, slot_frame);
        let counters = self.viewfinder.counters_mut();
        match recorded {
            Recorded::IspNew { processed, shown } => {
                if processed {
                    counters.frames_processed += 1;
                    if !shown
                        && matches!(content, Content::IspNew { plan, .. } if plan.presentation == IspPresentation::HideUntilColorKnown)
                    {
                        counters.frames_hidden_cold_start += 1;
                    }
                }
                self.isp_image_shown = processed && shown;
            }
            Recorded::Recompose { shown } => {
                if shown {
                    counters.recomposed += 1;
                }
                self.isp_image_shown = shown;
            }
            Recorded::Mosaic | Recorded::Black => self.isp_image_shown = false,
        }
    }

    /// Счётчики и «последний показанный» по итогу принятого сабмита.
    fn note_submitted_content(
        &mut self,
        content: &Content,
        recorded: Recorded,
        change: FrameChange,
        new_lease: Option<&RawFrameLease>,
        outcome: &Result<GpuPresentOutcome, SwapchainError>,
    ) {
        let present_id = match outcome {
            Ok(GpuPresentOutcome::Presented { present_id } | GpuPresentOutcome::Suboptimal { present_id }) => {
                Some(*present_id)
            }
            Ok(GpuPresentOutcome::NeedsRecreate) | Err(_) => None,
        };
        let Some(present_id) = present_id else { return };
        let new_frame_shown = match recorded {
            Recorded::Mosaic => change == FrameChange::Replace,
            Recorded::IspNew { processed, shown } => processed && shown,
            Recorded::Recompose { .. } | Recorded::Black => false,
        };
        let redrawn = match recorded {
            Recorded::Mosaic => change == FrameChange::Keep && matches!(content, Content::Mosaic { .. }),
            Recorded::Recompose { shown } => shown,
            Recorded::IspNew { .. } | Recorded::Black => false,
        };
        match new_lease {
            Some(lease) if new_frame_shown => {
                let passport = lease.passport();
                self.stats.note_new_frame_presented(
                    PresentedCameraFrame {
                        sequence: passport.sequence.0,
                        sensor_timestamp_nanos: passport.sensor_timestamp.as_nanos(),
                        frame_number: passport.capture.details().map(|details| details.result.frame_number.0),
                        present_id,
                    },
                    self.history_capacity,
                );
            }
            _ if redrawn => self.stats.camera_frame_redraws += 1,
            _ => {}
        }
    }

    /// Итог экспорта fence: отдаём уходящие кадры или переходим в режим «ждать завершения серии».
    fn finish_release_export(&mut self, exported: Result<GpuReleaseFence, GpuError>, serial: SubmissionSerial) {
        match exported {
            Ok(fence) => {
                self.stats.release_fences_exported += 1;
                let waiting = self.ledger.release_retiring_after_fence(fence);
                if waiting > 0 {
                    tracing::warn!(target: LOG_TARGET, waiting, "часть лизингов ждёт следующего fence");
                }
            }
            Err(error) => {
                self.stats.release_export_failures += 1;
                self.recovery.note_export_failed(serial);
                tracing::warn!(
                    target: LOG_TARGET,
                    %error,
                    "экспорт release-fence не удался: лизинги вернём по завершению серий сабмитов, без fence раньше не отпускаем"
                );
            }
        }
    }

    /// Заменяет залипший семафор экспорта (без ожиданий GPU: замена разрешена, когда завершён сабмит,
    /// сигналивший старый семафор; неудачи повторяются с паузой в кадрах, см. `export_recovery`).
    fn maintain_export_semaphore(&mut self, completed: SubmissionSerial) {
        if self.recovery.on_frame(completed) != RecoveryStep::TryRecreate {
            return;
        }
        match ExportableSemaphore::new(&self.context) {
            Ok(fresh) => {
                // Старый семафор уничтожается здесь: GPU закончил его сигнал (completed >= signaled_by).
                self.export = fresh;
                self.recovery.note_recreate_result(true);
            }
            Err(error) => {
                self.recovery.note_recreate_result(false);
                tracing::warn!(target: LOG_TARGET, %error, "новый семафор экспорта не создан: повтор позже");
            }
        }
    }

    /// Поток неактивен, показанного кадра нет и GPU точно закончил всё отправленное — импорты не нужны.
    fn release_imports_when_gpu_is_done(&mut self) {
        if self.ledger.is_empty() && self.tracker.everything_completed() && self.importer.imports_alive() > 0 {
            self.importer.release_all_imports_gpu_idle();
        }
    }
}

/// Ошибка подготовки нового кадра (причина уже в тексте).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct NewFrameError(String);

impl From<CameraImportError> for NewFrameError {
    fn from(error: CameraImportError) -> Self {
        Self(error.to_string())
    }
}

/// Отказ создания сессии: причина и статистика видоискателя, которую надо вернуть владельцу.
pub struct CameraSessionFailure {
    /// Почему сессия не создана.
    pub error: CameraSessionError,
    /// Статистика видоискателя (владелец — бэкенд).
    pub viewfinder: ViewfinderStats,
}

/// Не удалось создать сессию показа камеры.
#[derive(Debug, thiserror::Error)]
pub enum CameraSessionError {
    /// Фабрика импортёра отказала.
    #[error("импортёр кадров камеры: {0}")]
    Importer(CameraImportError),
    /// Экспортируемый семафор не создан.
    #[error("экспортируемый семафор release-fence: {0}")]
    ExportSemaphore(GpuError),
    /// Настройки AWB отвергнуты.
    #[error(transparent)]
    WhiteBalance(#[from] super::white_balance::WhiteBalanceSetupError),
    /// Настройки AE отвергнуты.
    #[error(transparent)]
    AutoExposure(#[from] AutoExposureSetupError),
    /// Период статистики кадра нулевой (конфиг должен был отвергнуть это при старте).
    #[error("viewfinder.auto_exposure.statistics_every_n_frames должен быть не меньше 1")]
    StatisticsPeriod,
}
