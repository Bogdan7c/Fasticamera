//! Кэш вариантов пайплайна ISP видоискателя.
//!
//! Вариант = SPIR-V (источник RAW10/RAW16/нормированная плоскость × квалификатор формата выхода × способ сведения AWB, один на
//! весь ISP — [`AwbReduction`]) + specialization-константы (размер группы, [`IspStageSet`], модель основы тона,
//! раскладка групп по плиткам AWB). Создаётся по требованию при первом кадре с таким ключом, а при включённой заготовке
//! ([`VariantPrewarm`]) вместе с ним создаётся его семейство ([`super::variant_family`]): остальные основы, кадр со
//! статистикой и без, обе раскладки — чтобы смена любой из этих осей не компилировала пайплайн в кадре.
//! Кэш ограничен (`pipeline_variant_capacity`): при переполнении самый давно использованный вариант (заготовленные и ни
//! разу не использованные — первыми) уходит в отложенное уничтожение ([`super::retirement`]) — его могут ещё читать
//! отправленные кадры. Всё созданное, вытесненное и потраченное на компиляцию считается ([`VariantCacheStats`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpu_vulkan::compute::{BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::storage_image::StorageImageFormat;

use super::awb_group_layout::AwbGroupLayout;
use super::awb_reduction::AwbReduction;
use super::background_prewarm::{BackgroundPrewarm, BuildJob, Claim, PrewarmResult};
use super::config::VariantPrewarm;
use super::error::ViewfinderError;
use super::retirement::RecordSerial;
use super::stages::{IspStage, IspStageSet};
use super::variant_family::{FamilyContext, related_variants};
use super::variant_stats::{CreationOutcome, VariantCacheStats};
use crate::shaders::blobs;
use crate::tone_base::ToneBaseKind;

/// Вид входа шейдера (разный тип привязки 0 — разный SPIR-V).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SourceKind {
    /// Упакованный буфер RAW10.
    PackedRaw10,
    /// Картинка `R16_UINT`.
    SampledRaw16,
    /// Нормированная плоскость мозаики f32 (`crate::normalized_plane`): уровни, виньетирование, баланс и обрезку уже
    /// сделал проход, писавший её; статистики AWB у этого источника нет.
    NormalizedPlane,
    /// Ячейковое изображение `RGBA16F` (`DN 0..1024` после уровней, виньетирования, баланса и шумодава).
    CleanedCellImage,
}

impl SourceKind {
    pub fn of(source: &MosaicSource) -> Self {
        match source {
            MosaicSource::PackedRaw10 { .. } => Self::PackedRaw10,
            MosaicSource::SampledR16 { .. } => Self::SampledRaw16,
        }
    }
}

/// Ключ варианта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct VariantKey {
    pub source: SourceKind,
    pub format: StorageImageFormat,
    pub stages: IspStageSet,
    /// Основа тона: другая модель — другой вариант (specialization-константа `TONE_BASE_MODEL`).
    pub tone_base: ToneBaseKind,
    /// Как группы лежат на плитках AWB: короткий путь статистики или общий. Решает CPU по геометрии кадра; у вариантов,
    /// где он ничего не меняет (статистика выключена, сведение через subgroup), всегда `General`.
    pub awb_group_layout: AwbGroupLayout,
}

/// Привязки набора дескрипторов (номер = позиция; зеркало `viewfinder_isp.glsl`).
pub(crate) const BINDING_SOURCE: u32 = 0;
pub(crate) const BINDING_PARAMETERS: u32 = 1;
pub(crate) const BINDING_OUTPUT: u32 = 2;
pub(crate) const BINDING_AWB_TILES: u32 = 3;
pub(crate) const BINDING_LENS_SHADING_MAP: u32 = 4;
pub(crate) const BINDING_TONE_BASE: u32 = 5;
pub(crate) const BINDING_LOOK: u32 = 6;
pub(crate) const BINDING_LOOK_LUT: u32 = 7;
/// `constant_id` выбора модели основы тона в шейдере (стадии занимают 2…11 и 13…14).
const TONE_BASE_CONSTANT_ID: u32 = 12;
/// `constant_id` раскладки групп по плиткам AWB (`AWB_GROUPS_IN_ONE_TILE` в шейдере).
const AWB_GROUP_LAYOUT_CONSTANT_ID: u32 = 16;

/// SPIR-V варианта под источник, формат выхода и способ сведения AWB (суффикс `_SUBGROUP` — с быстрым
/// путём `subgroupAdd`; его можно создавать только на устройстве с арифметикой subgroup в compute).
fn spirv(source: SourceKind, format: StorageImageFormat, reduction: AwbReduction) -> &'static [u8] {
    use AwbReduction::{SharedMemoryWindow, SubgroupSingleTile};
    use SourceKind::{CleanedCellImage, NormalizedPlane, PackedRaw10, SampledRaw16};
    use StorageImageFormat::{A2B10G10R10Unorm, Rgba16Float};
    match (source, format, reduction) {
        (PackedRaw10, Rgba16Float, SharedMemoryWindow) => blobs::VIEWFINDER_RAW10_RGBA16F_COMP,
        (PackedRaw10, A2B10G10R10Unorm, SharedMemoryWindow) => blobs::VIEWFINDER_RAW10_RGB10A2_COMP,
        (SampledRaw16, Rgba16Float, SharedMemoryWindow) => blobs::VIEWFINDER_RAW16_RGBA16F_COMP,
        (SampledRaw16, A2B10G10R10Unorm, SharedMemoryWindow) => blobs::VIEWFINDER_RAW16_RGB10A2_COMP,
        (PackedRaw10, Rgba16Float, SubgroupSingleTile) => blobs::VIEWFINDER_RAW10_RGBA16F_SUBGROUP_COMP,
        (PackedRaw10, A2B10G10R10Unorm, SubgroupSingleTile) => blobs::VIEWFINDER_RAW10_RGB10A2_SUBGROUP_COMP,
        (SampledRaw16, Rgba16Float, SubgroupSingleTile) => blobs::VIEWFINDER_RAW16_RGBA16F_SUBGROUP_COMP,
        (SampledRaw16, A2B10G10R10Unorm, SubgroupSingleTile) => blobs::VIEWFINDER_RAW16_RGB10A2_SUBGROUP_COMP,
        (NormalizedPlane, Rgba16Float, SharedMemoryWindow) => blobs::VIEWFINDER_PLANE_RGBA16F_COMP,
        (NormalizedPlane, A2B10G10R10Unorm, SharedMemoryWindow) => blobs::VIEWFINDER_PLANE_RGB10A2_COMP,
        (NormalizedPlane, Rgba16Float, SubgroupSingleTile) => blobs::VIEWFINDER_PLANE_RGBA16F_SUBGROUP_COMP,
        (NormalizedPlane, A2B10G10R10Unorm, SubgroupSingleTile) => blobs::VIEWFINDER_PLANE_RGB10A2_SUBGROUP_COMP,
        (CleanedCellImage, Rgba16Float, SharedMemoryWindow) => blobs::VIEWFINDER_CELL_IMAGE_RGBA16F_COMP,
        (CleanedCellImage, A2B10G10R10Unorm, SharedMemoryWindow) => blobs::VIEWFINDER_CELL_IMAGE_RGB10A2_COMP,
        (CleanedCellImage, Rgba16Float, SubgroupSingleTile) => blobs::VIEWFINDER_CELL_IMAGE_RGBA16F_SUBGROUP_COMP,
        (CleanedCellImage, A2B10G10R10Unorm, SubgroupSingleTile) => blobs::VIEWFINDER_CELL_IMAGE_RGB10A2_SUBGROUP_COMP,
    }
}

fn source_binding_kind(source: SourceKind) -> BindingKind {
    match source {
        SourceKind::PackedRaw10 | SourceKind::NormalizedPlane => BindingKind::ReadOnlyStorageBuffer,
        SourceKind::SampledRaw16 | SourceKind::CleanedCellImage => BindingKind::SampledImage,
    }
}

/// Давность использования варианта (для вытеснения). Заготовленный, но ни разу не использованный вариант НЕ «свежее»
/// рабочего: он старше любого использованного и вытесняется первым.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Recency {
    /// Создан заготовкой и ещё ни разу не использовался кадром.
    NeverUsed,
    /// Последний раз использован записью с этим номером.
    UsedAt(RecordSerial),
}

struct CachedVariant {
    pipeline: ComputePipeline,
    last_used: Recency,
}

/// Вытесненный из кэша пайплайн: вызывающий обязан отдать его в отложенное уничтожение (его могут ещё читать
/// отправленные кадры), а не бросить.
pub(crate) type EvictedPipeline = Option<ComputePipeline>;

/// Создатель пайплайнов вариантов: всё, что нужно знать о ISP, кроме ключа (одинаково для всех вариантов).
#[derive(Debug, Clone, Copy)]
pub(crate) struct VariantBuilder {
    local_size: LocalSize,
    frame_slots: usize,
    awb_reduction: AwbReduction,
}

/// Ограниченный кэш вариантов.
pub(crate) struct VariantCache {
    entries: HashMap<VariantKey, CachedVariant>,
    capacity: usize,
    builder: VariantBuilder,
    /// Этот ISP уже записывал кадры со статистикой AWB: тогда у кадра без неё заготавливаются и варианты со статистикой.
    statistics_in_use: bool,
    stats: VariantCacheStats,
    /// Фоновая заготовка (есть, пока рабочий поток жив).
    background: Option<BackgroundPrewarm>,
    /// Состояние фона: от него зависит, куда пойдёт заготовка при `VariantPrewarm::InBackground`.
    background_state: BackgroundState,
    /// Сколько кадр ждёт вариант, который фон компилирует прямо сейчас.
    background_wait_limit: Duration,
}

/// Состояние фоновой заготовки кэша.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundState {
    /// Фон не подключён (не запрашивался или ОС не дала поток): `InBackground` исполняется на потоке рендера.
    NotAttached,
    /// Фон работает.
    Active,
    /// Фон прервался (паника задания): варианты создаются по требованию, как при `Off`.
    Aborted,
}

/// Где исполняется заготовка семейства для этого кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrewarmPlace {
    Background,
    RenderThread,
    Nowhere,
}

/// Как кэш создаёт пайплайн варианта (шов: настоящий — [`VariantBuilder::build`], в тестах — с отказами).
type BuildVariant<'a> = dyn FnMut(VariantKey) -> Result<ComputePipeline, ViewfinderError> + 'a;

impl VariantCache {
    pub fn new(capacity: usize, local_size: LocalSize, frame_slots: usize, awb_reduction: AwbReduction) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            builder: VariantBuilder {
                local_size,
                frame_slots,
                awb_reduction,
            },
            statistics_in_use: false,
            stats: VariantCacheStats::default(),
            background: None,
            background_state: BackgroundState::NotAttached,
            background_wait_limit: Duration::from_secs(1),
        }
    }

    /// Подключает фоновую заготовку; `wait_limit` — сколько кадр ждёт вариант, который фон компилирует сейчас.
    pub fn attach_background(&mut self, background: BackgroundPrewarm, wait_limit: Duration) {
        self.background = Some(background);
        self.background_state = BackgroundState::Active;
        self.background_wait_limit = wait_limit;
    }

    /// Фон запрошен, но запустить его не удалось: заготовка пойдёт на потоке рендера (см. `VariantPrewarm::InBackground`).
    pub fn note_background_unavailable(&mut self) {
        self.stats.background_unavailable = true;
    }

    /// Создатель вариантов для фонового потока: тот же, что у кадра, с клоном контекста (всё общее — потокобезопасно,
    /// см. описание `background_prewarm`).
    pub fn background_build_job(&self, context: &GpuContext) -> BuildJob {
        let builder = self.builder;
        let context = context.clone();
        Arc::new(move |key| builder.build(&context, key))
    }

    /// Ждёт, пока фон выполнит все задания (для тестов и диагностики). `true` — фона нет или он закончил.
    pub fn wait_for_background_idle(&self, timeout: Duration) -> bool {
        self.background
            .as_ref()
            .is_none_or(|background| background.wait_until_idle(timeout))
    }

    /// Подбирает готовое от фона БЕЗ ожидания и кладёт в свободные места кэша (вытеснений нет). Лишнее (дубль, нет места)
    /// уничтожается сразу: такой пайплайн ни разу не записывался в команды, ждать GPU незачем. Возвращает, сколько принято.
    pub fn adopt_prewarmed(&mut self) -> usize {
        let Some(background) = self.background.as_ref() else {
            return 0;
        };
        let batch = background.take_ready();
        self.stats.background_drained_after = background.drained_after();
        let mut adopted = 0;
        for result in batch.results {
            if self.adopt_one(result) {
                adopted += 1;
            }
        }
        if let Some(reason) = batch.aborted {
            tracing::error!(
                target: "fasticamera::isp_viewfinder",
                %reason,
                "фоновая заготовка вариантов прервалась: варианты создаются по требованию в кадре"
            );
            self.stats.background_aborted = true;
            self.background_state = BackgroundState::Aborted;
            // Поток уже вышел: Drop только присоединяет его.
            self.background = None;
        }
        adopted
    }

    /// Кладёт один фоновый результат в свободное место; `true` — принят.
    fn adopt_one(&mut self, result: PrewarmResult) -> bool {
        let PrewarmResult { key, outcome, compile } = result;
        match outcome {
            Ok(pipeline) => {
                if self.entries.contains_key(&key) || self.entries.len() >= self.capacity {
                    self.stats.background_discarded += 1;
                    return false;
                }
                self.entries.insert(
                    key,
                    CachedVariant {
                        pipeline,
                        last_used: Recency::NeverUsed,
                    },
                );
                self.stats.note_background_adopted(compile);
                true
            }
            Err(error) => {
                tracing::warn!(
                    target: "fasticamera::isp_viewfinder",
                    %error,
                    ?key,
                    "фоновая заготовка варианта не удалась: он будет создан на первом кадре, которому понадобится"
                );
                self.stats.prewarm_failed += 1;
                false
            }
        }
    }

    /// Где исполнять заготовку при запрошенном способе `requested`.
    fn prewarm_place(&self, requested: VariantPrewarm) -> PrewarmPlace {
        match requested {
            VariantPrewarm::Off => PrewarmPlace::Nowhere,
            VariantPrewarm::OnRenderThread => PrewarmPlace::RenderThread,
            VariantPrewarm::InBackground => match self.background_state {
                BackgroundState::Active => PrewarmPlace::Background,
                BackgroundState::NotAttached => PrewarmPlace::RenderThread,
                BackgroundState::Aborted => PrewarmPlace::Nowhere,
            },
        }
    }

    /// Ставит в очередь фона недостающие родственные варианты ключа (в порядке срочности, не больше свободных мест).
    fn enqueue_family(&mut self, key: VariantKey) {
        let Some(background) = self.background.as_ref() else {
            return;
        };
        let context = FamilyContext {
            awb_reduction: self.builder.awb_reduction,
            statistics_in_use: self.statistics_in_use,
        };
        // Одно место займёт сам `key` (его создают сразу после постановки семейства в очередь).
        let slot_of_the_key = 1;
        let free = self
            .capacity
            .saturating_sub(self.entries.len() + background.reserved_slots() + slot_of_the_key);
        let wanted: Vec<VariantKey> = related_variants(key, context)
            .into_iter()
            .filter(|sibling| !self.entries.contains_key(sibling))
            .take(free)
            .collect();
        background.enqueue(wanted);
    }

    /// Способ сведения статистики AWB у всех вариантов кэша.
    pub fn awb_reduction(&self) -> AwbReduction {
        self.builder.awb_reduction
    }

    /// Сколько вариантов создано и держится.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Счётчики и времена кэша (накопительные) плюс текущее число вариантов.
    pub fn stats(&self) -> VariantCacheStats {
        VariantCacheStats {
            in_cache: self.entries.len(),
            ..self.stats
        }
    }

    /// Готовит вариант `key` для записи `serial`. Если кэш полон, вытесняет самый давно использованный вариант
    /// (никогда не использованные заготовки — первыми) и отдаёт его вызывающему для отложенного уничтожения.
    ///
    /// Если вариант создан сейчас и заготовка разрешена (`prewarm`), следом заготавливается его семейство
    /// ([`related_variants`]): смена основы, зум и чередование статистики не будут компилировать пайплайн в кадре.
    /// Заготовка занимает ТОЛЬКО свободные места и не роняет кадр: ошибка создания считается и пишется в журнал.
    pub fn prepare(
        &mut self,
        context: &GpuContext,
        key: VariantKey,
        serial: RecordSerial,
        prewarm: VariantPrewarm,
    ) -> Result<EvictedPipeline, ViewfinderError> {
        let builder = self.builder;
        self.prepare_with(key, serial, prewarm, &mut |variant| builder.build(context, variant))
    }

    /// То же, что [`Self::prepare`], с заданным способом создания пайплайна (шов для тестов отказов).
    fn prepare_with(
        &mut self,
        key: VariantKey,
        serial: RecordSerial,
        prewarm: VariantPrewarm,
        build: &mut BuildVariant<'_>,
    ) -> Result<EvictedPipeline, ViewfinderError> {
        // Готовое от фона подбирается в начале каждого кадра, без ожидания.
        self.adopt_prewarmed();
        // Раньше проверки кэша: даже попадание в кэш говорит, что статистика в работе.
        if key.stages.contains(IspStage::AwbStatistics) {
            self.statistics_in_use = true;
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            // Использование обновляет давность: рабочий вариант не вытесняется раньше заготовленных и забытых.
            entry.last_used = Recency::UsedAt(serial);
            return Ok(None);
        }
        let stall_started = Instant::now();
        let place = self.prewarm_place(prewarm);
        // Семейство ставится в очередь ДО компиляции своего ключа: фон строит ближайший парный вариант параллельно.
        if place == PrewarmPlace::Background {
            self.enqueue_family(key);
        }
        // Сначала создаём (ошибка — кэш не тронут), потом вытесняем.
        let pipeline = self.obtain_missing(key, build)?;
        let evicted = if self.entries.len() >= self.capacity {
            self.evict_least_recently_used()
        } else {
            None
        };
        self.entries.insert(
            key,
            CachedVariant {
                pipeline,
                last_used: Recency::UsedAt(serial),
            },
        );
        if place == PrewarmPlace::RenderThread {
            self.prewarm_related(key, build);
        }
        self.stats.note_render_stall(stall_started.elapsed());
        Ok(evicted)
    }

    /// Добывает пайплайн варианта, которого нет в кэше: у фона (готовый или текущая компиляция) либо компилирует сам.
    /// Не компилирует то, что фон выдал или компилирует, и не отдаёт фону то, что компилирует сам: ключ вынимается
    /// из очереди.
    fn obtain_missing(
        &mut self,
        key: VariantKey,
        build: &mut BuildVariant<'_>,
    ) -> Result<ComputePipeline, ViewfinderError> {
        let (claim, waited) = match self.background.as_ref() {
            Some(background) => {
                let waiting_since = Instant::now();
                let claim = background.claim(&key, self.background_wait_limit);
                (claim, waiting_since.elapsed())
            }
            None => (Claim::Unknown, Duration::ZERO),
        };
        let background_pending = match claim {
            Claim::Delivered(result) => match result.outcome {
                Ok(pipeline) => {
                    // Ожидание короче миллисекунды — это готовый результат, а не остановка кадра.
                    if waited > Duration::from_millis(1) {
                        self.stats.note_background_wait(waited);
                    }
                    self.stats.note_background_adopted(result.compile);
                    return Ok(pipeline);
                }
                Err(error) => {
                    tracing::warn!(
                        target: "fasticamera::isp_viewfinder",
                        %error,
                        "фон не смог создать нужный кадру вариант: создаём в кадре"
                    );
                    self.stats.prewarm_failed += 1;
                    false
                }
            },
            Claim::Withdrawn | Claim::TimedOut => true,
            Claim::Unknown => false,
        };
        let started = Instant::now();
        let built = build(key);
        let elapsed = started.elapsed();
        match built {
            Ok(pipeline) => {
                self.stats.note_frame_creation(CreationOutcome::Created, elapsed);
                if background_pending {
                    self.stats.created_in_frame_while_background_pending += 1;
                }
                Ok(pipeline)
            }
            Err(error) => {
                self.stats.note_frame_creation(CreationOutcome::Failed, elapsed);
                Err(error)
            }
        }
    }

    /// Заготовка семейства ключа `key`: создаёт родственные варианты, которых нет. Занимает ТОЛЬКО свободные места
    /// кэша: не вытесняет ничего (ни вариант текущего кадра, ни недавно использованные), а при нехватке места
    /// останавливается. Заготовленный вариант помечается «ни разу не использован». Ошибка создания не роняет кадр
    /// (рисуется вариантом `key`, он уже готов): она считается и пишется в журнал.
    fn prewarm_related(&mut self, key: VariantKey, build: &mut BuildVariant<'_>) {
        let context = FamilyContext {
            awb_reduction: self.builder.awb_reduction,
            statistics_in_use: self.statistics_in_use,
        };
        let started = Instant::now();
        let (mut created, mut failed) = (0_u64, 0_u64);
        for sibling in related_variants(key, context) {
            if self.entries.contains_key(&sibling) {
                continue;
            }
            if self.entries.len() >= self.capacity {
                break;
            }
            match build(sibling) {
                Ok(pipeline) => {
                    self.entries.insert(
                        sibling,
                        CachedVariant {
                            pipeline,
                            last_used: Recency::NeverUsed,
                        },
                    );
                    created += 1;
                }
                Err(error) => {
                    tracing::warn!(
                        target: "fasticamera::isp_viewfinder",
                        %error,
                        ?sibling,
                        "заготовка родственного варианта не удалась: он будет создан на первом кадре, которому понадобится"
                    );
                    failed += 1;
                }
            }
        }
        if created + failed > 0 {
            self.stats.note_prewarm(created, failed, started.elapsed());
        }
    }

    /// Пайплайн подготовленного варианта.
    pub fn pipeline_mut(&mut self, key: &VariantKey) -> Result<&mut ComputePipeline, ViewfinderError> {
        self.entries
            .get_mut(key)
            .map(|entry| &mut entry.pipeline)
            .ok_or_else(|| ViewfinderError::InvalidConfig {
                what: format!("вариант {key:?} не подготовлен (внутренняя ошибка порядка вызовов)"),
            })
    }

    /// Подтверждает всем вариантам, что fence слота сигнален (наборы слота снова можно переписывать).
    pub fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), ViewfinderError> {
        for entry in self.entries.values() {
            entry.pipeline.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }

    fn evict_least_recently_used(&mut self) -> Option<ComputePipeline> {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| *key)?;
        self.stats.evicted += 1;
        self.entries.remove(&oldest).map(|entry| entry.pipeline)
    }
}

impl VariantBuilder {
    /// Создаёт (компилирует) пайплайн варианта `key`.
    pub fn build(&self, context: &GpuContext, key: VariantKey) -> Result<ComputePipeline, ViewfinderError> {
        let mut specialization = vec![
            SpecializationConstant {
                constant_id: 0,
                value: self.local_size.x.get(),
            },
            SpecializationConstant {
                constant_id: 1,
                value: self.local_size.y.get(),
            },
        ];
        specialization.extend(key.stages.specialization_constants());
        specialization.push(SpecializationConstant {
            constant_id: TONE_BASE_CONSTANT_ID,
            value: key.tone_base.model_id(),
        });
        specialization.push(SpecializationConstant {
            constant_id: AWB_GROUP_LAYOUT_CONSTANT_ID,
            value: key.awb_group_layout.specialization_value(),
        });
        let bindings = [
            source_binding_kind(key.source),
            BindingKind::UniformBuffer,
            BindingKind::StorageImageWrite,
            BindingKind::ReadWriteStorageBuffer,
            BindingKind::ReadOnlyStorageBuffer,
            BindingKind::UniformBuffer,
            BindingKind::UniformBuffer,
            BindingKind::ReadOnlyStorageBuffer,
        ];
        Ok(ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-viewfinder",
                spirv: spirv(key.source, key.format, self.awb_reduction),
                bindings: &bindings,
                push_constant_bytes: 0,
                specialization: &specialization,
                frame_slots: self.frame_slots,
            },
        )?)
    }
}

#[cfg(test)]
#[path = "variants_tests.rs"]
mod tests;
