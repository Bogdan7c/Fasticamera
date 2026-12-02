//! Стороны сравнения движка: какие цепочки GPU есть, какие кадры они видели и когда их памяти верить.
//!
//! # Стороны по путям
//! * Качественный путь: продукт (цепочка V4 без шва) и наборы A, B (цепочка V4 со своей цепочкой стадий).
//! * Видоискатель: продукт — слитый проход как есть; наборы A, B — передний проход → стадии набора → видоискатель из
//!   плоскости (`PlaneViewfinderSide`). Память стадий видоискателя своя: та же стадия качественного пути её не делит.
//!
//! # Правило памяти стороны
//! Память стадий стороны продолжается, только если сторона обработала предыдущий кадр серии. Сторона, которую
//! какое-то время не показывали (сравнение переключили), пропустила кадры: перед следующим кадром её память
//! сбрасывается. Так несовпавшее не подмешивается (инвариант 3 плана `denoise`), что бы ни делал пользователь.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use lab_stages::{
    MemoryReset, MotionDemands, SettingsSet, StageFrameFacts, StageFrameOutcome, StageId, StageMemoryState,
    StageRegistry,
};

use super::alignment_api::AlignmentDisplay;
use super::api::{Comparison, IspPath, LabDemosaic, SettingsSlot, SideSource};
use crate::gpu::count_view::{CountView, CountViewError};
use crate::gpu::mosaic_tap::TapDemand;
use crate::gpu::plane_viewfinder_side::{PlaneSideError, PlaneViewfinderSide};
use crate::gpu::quality_side::{QualitySide, SideError};
use crate::gpu::removed_view::{RemovedView, RemovedViewError};
use crate::gpu::viewfinder_side::ViewfinderSide;
use crate::view::ComparisonLayout;

/// Сторона качественного пути и последний кадр, который она обработала.
struct TrackedSide {
    side: QualitySide,
    last_index: Option<u64>,
}

/// Сторона видоискателя набора и последний кадр, который она обработала.
struct TrackedPlaneSide {
    side: PlaneViewfinderSide,
    last_index: Option<u64>,
}

/// Продолжается ли память стороны на кадре `index` (правило модуля).
fn memory_continues(last_index: Option<u64>, index: u64, reset_requested: bool) -> bool {
    !reset_requested && index > 0 && last_index == Some(index - 1)
}

/// Все стороны движка для одного размера кадра.
pub(crate) struct Sides {
    extent: vk::Extent2D,
    product: Option<TrackedSide>,
    set_a: Option<TrackedSide>,
    set_b: Option<TrackedSide>,
    viewfinder: Option<ViewfinderSide>,
    /// Видоискатель наборов A и B (передний проход → стадии → видоискатель из плоскости).
    viewfinder_sets: [Option<TrackedPlaneSide>; 2],
    settings: [SettingsSet; 2],
    demosaic: [LabDemosaic; 2],
    /// Виды «что убрано» наборов A и B (создаются при первой нужде).
    removed: [Option<RemovedView>; 2],
    /// Виды «Сложилось кадров» наборов A и B (создаются при первой нужде).
    count_views: [Option<CountView>; 2],
    /// Нужен ли срез мозаики наборам A и B (применяется к стороне при создании и при смене).
    tap_demand: [TapDemand; 2],
}

impl Sides {
    /// Пустой набор сторон под кадр `extent`: стороны создаются при первой нужде.
    pub(crate) fn new(extent: vk::Extent2D, settings: [SettingsSet; 2]) -> Self {
        Self {
            extent,
            product: None,
            set_a: None,
            set_b: None,
            viewfinder: None,
            viewfinder_sets: [None, None],
            settings,
            demosaic: [LabDemosaic::default(); 2],
            removed: [None, None],
            count_views: [None, None],
            tap_demand: [TapDemand::Off; 2],
        }
    }

    /// Просит или снимает срез мозаики у набора (применяется и к уже созданной стороне, и к будущей).
    pub(crate) fn set_tap_demand(&mut self, slot: SettingsSlot, demand: TapDemand) {
        self.tap_demand[slot_index(slot)] = demand;
        let source = match slot {
            SettingsSlot::A => SideSource::SetA,
            SettingsSlot::B => SideSource::SetB,
        };
        if let Some(tracked) = self.tracked_mut(source) {
            tracked.side.set_tap_demand(demand);
        }
    }

    /// Вид «что убрано» набора (создаётся при первой нужде).
    pub(crate) fn removed_view(
        &mut self,
        context: &GpuContext,
        slot: SettingsSlot,
    ) -> Result<&mut RemovedView, RemovedViewError> {
        let entry = &mut self.removed[slot_index(slot)];
        let view = match entry.take() {
            Some(view) => view,
            None => RemovedView::new(context)?,
        };
        Ok(entry.insert(view))
    }

    /// Записывает разность «до − после» набора `slot` в картинку его вида. Вид должен быть создан
    /// ([`Self::removed_view`]), срез стороны набора — записан (кадр со срезом уже в этом командном буфере или
    /// в завершённом).
    pub(crate) fn record_removed(
        &mut self,
        slot: SettingsSlot,
        command_buffer: vk::CommandBuffer,
        gain: crate::removed_gain::RemovedGain,
    ) -> Result<(), SideError> {
        let side = match slot {
            SettingsSlot::A => self.set_a.as_ref(),
            SettingsSlot::B => self.set_b.as_ref(),
        };
        let planes = side
            .and_then(|tracked| tracked.side.tap())
            .and_then(|tap| tap.planes())
            .ok_or(crate::gpu::mosaic_tap::TapError::NotReady {
                what: "у набора нет записанного среза",
            })?;
        let view = self.removed[slot_index(slot)].as_mut().ok_or(SideError::NoPicture)?;
        view.record(command_buffer, &planes, gain)?;
        Ok(())
    }

    /// Fence кадра сигнален: освобождает наборы дескрипторов видов «что убрано».
    pub(crate) fn release_removed_after_fence(&self) -> Result<(), SideError> {
        for view in self.removed.iter().flatten() {
            view.release_after_fence()?;
        }
        Ok(())
    }

    /// Готовый вид «что убрано» (без создания).
    pub(crate) fn existing_removed(&self, slot: SettingsSlot) -> Option<&RemovedView> {
        self.removed[slot_index(slot)].as_ref()
    }

    /// Новый набор настроек.
    pub(crate) fn set_settings(&mut self, slot: SettingsSlot, settings: SettingsSet) {
        let (index, tracked) = match slot {
            SettingsSlot::A => (0, &mut self.set_a),
            SettingsSlot::B => (1, &mut self.set_b),
        };
        if let Some(tracked) = tracked {
            tracked.side.apply(&settings);
        }
        if let Some(tracked) = &mut self.viewfinder_sets[index] {
            tracked.side.apply(&settings);
        }
        self.settings[index] = settings;
    }

    /// Меняет демозаик стороны A или B (пересоздаёт пайплайн качественной стороны при следующем кадре).
    pub(crate) fn set_demosaic(&mut self, slot: SettingsSlot, demosaic: LabDemosaic) {
        let index = slot_index(slot);
        if self.demosaic[index] != demosaic {
            self.demosaic[index] = demosaic;
            match slot {
                SettingsSlot::A => self.set_a = None,
                SettingsSlot::B => self.set_b = None,
            }
        }
    }

    /// Сторона качественного пути (создаётся при первой нужде, с текущим набором).
    pub(crate) fn quality(
        &mut self,
        context: &GpuContext,
        source: SideSource,
        registry: &StageRegistry,
    ) -> Result<&mut QualitySide, SideError> {
        let extent = self.extent;
        let tap_demand = match source.quality_side() {
            SideSource::SetB => self.tap_demand[1],
            _ => self.tap_demand[0],
        };
        let (slot, settings, demosaic) = match source.quality_side() {
            SideSource::Product => (&mut self.product, None, LabDemosaic::Menon),
            SideSource::SetA => (&mut self.set_a, Some(&self.settings[0]), self.demosaic[0]),
            SideSource::SetB => (&mut self.set_b, Some(&self.settings[1]), self.demosaic[1]),
            SideSource::Removed(_) | SideSource::Alignment(_) | SideSource::CountMap(_) => {
                return Err(SideError::NoPicture);
            }
        };
        let tracked = match slot.take() {
            Some(tracked) => tracked,
            None => {
                let mut side = match settings {
                    None => QualitySide::product(context, extent)?,
                    Some(_) => QualitySide::with_stages_and_demosaic(context, extent, registry, demosaic.to_variant())?,
                };
                if let Some(settings) = settings {
                    side.apply(settings);
                    side.set_tap_demand(tap_demand);
                }
                TrackedSide { side, last_index: None }
            }
        };
        Ok(&mut slot.insert(tracked).side)
    }

    /// Готовит сторону пути `path` к кадру `index`: память продолжается, только если сторона видела `index − 1` и
    /// движок не просит сброса.
    pub(crate) fn prepare_for_frame(&mut self, path: IspPath, source: SideSource, index: u64, reset_requested: bool) {
        match path {
            IspPath::Quality => {
                if let Some(tracked) = self.tracked_mut(source)
                    && !memory_continues(tracked.last_index, index, reset_requested)
                {
                    tracked.side.reset_memory(MemoryReset::Seek);
                }
            }
            IspPath::Viewfinder => {
                if let Some(tracked) = self.plane_tracked_mut(source)
                    && !memory_continues(tracked.last_index, index, reset_requested)
                {
                    tracked.side.reset_memory(MemoryReset::Seek);
                }
            }
        }
    }

    /// Сторона пути `path` обработала кадр `index`.
    pub(crate) fn note_processed(&mut self, path: IspPath, source: SideSource, index: u64) {
        match path {
            IspPath::Quality => {
                if let Some(tracked) = self.tracked_mut(source) {
                    tracked.last_index = Some(index);
                }
            }
            IspPath::Viewfinder => {
                if let Some(tracked) = self.plane_tracked_mut(source) {
                    tracked.last_index = Some(index);
                }
            }
        }
    }

    /// Сбросить память наборов (запрос пользователя): следующий кадр начнёт её заново.
    pub(crate) fn reset_all_memory(&mut self) {
        for tracked in [&mut self.set_a, &mut self.set_b].into_iter().flatten() {
            tracked.side.reset_memory(MemoryReset::Requested);
            tracked.last_index = None;
        }
        for tracked in self.viewfinder_sets.iter_mut().flatten() {
            tracked.side.reset_memory(MemoryReset::Requested);
            tracked.last_index = None;
        }
    }

    /// Сторона видоискателя набора (создаётся при первой нужде, с текущим набором). У продукта такой стороны нет:
    /// его видоискатель — слитый проход ([`Self::viewfinder`]).
    pub(crate) fn plane_viewfinder(
        &mut self,
        context: &GpuContext,
        source: SideSource,
        registry: &StageRegistry,
    ) -> Result<&mut PlaneViewfinderSide, PlaneSideError> {
        let extent = self.extent;
        let Some(index) = set_index(source) else {
            return Err(PlaneSideError::Front(isp_vulkan::quality::QualityError::InvalidInput {
                what: format!("у источника {source:?} нет стороны видоискателя набора"),
            }));
        };
        let tracked = match self.viewfinder_sets[index].take() {
            Some(tracked) => tracked,
            None => {
                let mut side = PlaneViewfinderSide::new(context, extent, registry)?;
                side.apply(&self.settings[index]);
                TrackedPlaneSide { side, last_index: None }
            }
        };
        Ok(&mut self.viewfinder_sets[index].insert(tracked).side)
    }

    /// Готовая сторона видоискателя набора для записи кадра (без создания).
    pub(crate) fn existing_plane_viewfinder_mut(&mut self, source: SideSource) -> Option<&mut PlaneViewfinderSide> {
        self.plane_tracked_mut(source).map(|tracked| &mut tracked.side)
    }

    /// Готовая сторона видоискателя набора (без создания).
    pub(crate) fn existing_plane_viewfinder(&self, source: SideSource) -> Option<&PlaneViewfinderSide> {
        set_index(source)
            .and_then(|index| self.viewfinder_sets[index].as_ref())
            .map(|tracked| &tracked.side)
    }

    /// Какие ответы о движении нужны стадиям сторон `sides` пути `path` в следующем кадре.
    pub(crate) fn motion_demands(&self, path: IspPath, sides: &[SideSource]) -> MotionDemands {
        let mut demands = MotionDemands::default();
        for source in sides {
            let side_demands = match path {
                IspPath::Quality => self.existing_quality(*source).map(QualitySide::motion_demands),
                IspPath::Viewfinder => self
                    .existing_plane_viewfinder(*source)
                    .map(PlaneViewfinderSide::motion_demands),
            };
            if let Some(side_demands) = side_demands {
                demands.merge(side_demands);
            }
        }
        demands
    }

    /// Начала ли хоть одна стадия сторон `sides` опорную память заново на последнем кадре.
    pub(crate) fn any_anchor_restarted(&self, path: IspPath, sides: &[SideSource]) -> bool {
        sides.iter().any(|source| match path {
            IspPath::Quality => self
                .existing_quality(*source)
                .is_some_and(QualitySide::any_anchor_restarted_last_frame),
            IspPath::Viewfinder => self
                .existing_plane_viewfinder(*source)
                .is_some_and(PlaneViewfinderSide::any_anchor_restarted_last_frame),
        })
    }

    /// Подаёт факты кадра стадиям сторон `sides` пути `path` (до записи кадра).
    pub(crate) fn prepare_stage_frame(&mut self, path: IspPath, sides: &[SideSource], facts: &StageFrameFacts<'_>) {
        for source in sides {
            match path {
                IspPath::Quality => {
                    if let Some(side) = self.existing_quality_mut(*source) {
                        side.prepare_stage_frame(facts);
                    }
                }
                IspPath::Viewfinder => {
                    if let Some(side) = self.existing_plane_viewfinder_mut(*source) {
                        side.prepare_stage_frame(facts);
                    }
                }
            }
        }
    }

    /// Что включённые стадии наборов пути `path` сделали с последним кадром (для окна).
    pub(crate) fn stage_outcomes(&self, path: IspPath) -> Vec<(SideSource, StageId, StageFrameOutcome)> {
        [SideSource::SetA, SideSource::SetB]
            .into_iter()
            .flat_map(|source| {
                let outcomes = match path {
                    IspPath::Quality => self
                        .existing_quality(source)
                        .map(QualitySide::stage_outcomes)
                        .unwrap_or_default(),
                    IspPath::Viewfinder => self
                        .existing_plane_viewfinder(source)
                        .map(PlaneViewfinderSide::stage_outcomes)
                        .unwrap_or_default(),
                };
                outcomes
                    .into_iter()
                    .map(move |(stage, outcome)| (source, stage, outcome))
            })
            .collect()
    }

    /// Вид «Сложилось кадров» набора (создаётся при первой нужде).
    pub(crate) fn count_view(
        &mut self,
        context: &GpuContext,
        slot: SettingsSlot,
    ) -> Result<&mut CountView, CountViewError> {
        let entry = &mut self.count_views[slot_index(slot)];
        let view = match entry.take() {
            Some(view) => view,
            None => CountView::new(context)?,
        };
        Ok(entry.insert(view))
    }

    /// Записывает карту накопления стороны набора `slot` в картинку его вида. Вид должен быть создан
    /// ([`Self::count_view`]), кадр стороны — записан раньше в этом же командном буфере. Нет карты (стадий с памятью
    /// не включено) — отказ с объяснением: вид показывать нечего.
    pub(crate) fn record_count_map(
        &mut self,
        slot: SettingsSlot,
        command_buffer: vk::CommandBuffer,
    ) -> Result<(), CountViewError> {
        let side = match slot {
            SettingsSlot::A => self.set_a.as_ref(),
            SettingsSlot::B => self.set_b.as_ref(),
        };
        let Some((_, map)) = side.and_then(|tracked| tracked.side.count_map()) else {
            return Err(CountViewError::NoCountMap);
        };
        let view = self.count_views[slot_index(slot)]
            .as_mut()
            .ok_or(CountViewError::NoPicture)?;
        view.record(command_buffer, &map)
    }

    /// Fence кадра сигнален: освобождает наборы дескрипторов видов «Сложилось кадров».
    pub(crate) fn release_count_after_fence(&self) -> Result<(), CountViewError> {
        for view in self.count_views.iter().flatten() {
            view.release_after_fence()?;
        }
        Ok(())
    }

    /// Готовый вид «Сложилось кадров» (без создания).
    pub(crate) fn existing_count_view(&self, slot: SettingsSlot) -> Option<&CountView> {
        self.count_views[slot_index(slot)].as_ref()
    }

    /// Сторона видоискателя (создаётся при первой нужде).
    pub(crate) fn viewfinder(
        &mut self,
        context: &GpuContext,
    ) -> Result<&mut ViewfinderSide, isp_vulkan::viewfinder::ViewfinderError> {
        let side = match self.viewfinder.take() {
            Some(side) => side,
            None => ViewfinderSide::new(context)?,
        };
        Ok(self.viewfinder.insert(side))
    }

    /// Готовая сторона видоискателя для записи кадра (без создания).
    pub(crate) fn existing_viewfinder_mut(&mut self) -> Option<&mut ViewfinderSide> {
        self.viewfinder.as_mut()
    }

    /// Готовая сторона видоискателя (без создания).
    pub(crate) fn existing_viewfinder(&self) -> Option<&ViewfinderSide> {
        self.viewfinder.as_ref()
    }

    /// Готовая сторона качественного пути (без создания).
    pub(crate) fn existing_quality(&self, source: SideSource) -> Option<&QualitySide> {
        self.tracked(source).map(|tracked| &tracked.side)
    }

    /// Готовая сторона качественного пути для изменения (без создания).
    pub(crate) fn existing_quality_mut(&mut self, source: SideSource) -> Option<&mut QualitySide> {
        self.tracked_mut(source).map(|tracked| &mut tracked.side)
    }

    /// Память стадий наборов пути `path` для окна.
    pub(crate) fn memory_report(&self, path: IspPath) -> Vec<(SideSource, StageId, StageMemoryState)> {
        [SideSource::SetA, SideSource::SetB]
            .into_iter()
            .flat_map(|source| {
                let states = match path {
                    IspPath::Quality => self.tracked(source).map(|tracked| tracked.side.memory_states()),
                    IspPath::Viewfinder => self
                        .existing_plane_viewfinder(source)
                        .map(PlaneViewfinderSide::memory_states),
                };
                states
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |(stage, state)| (source, stage, state))
            })
            .collect()
    }

    /// Какие стороны качественного пути нужны для сравнения (без повторов, слева направо). Одна сторона на всё
    /// окно — считается только она: вторая была бы лишним Menon на кадр.
    ///
    /// На пути видоискателя стороны — продукт (слитый проход) и наборы (видоискатель из плоскости со стадиями); виды
    /// по мозаике там не считаются и показывают продукт.
    pub(crate) fn needed(path: IspPath, comparison: &Comparison) -> Vec<SideSource> {
        let (left, right) = match comparison.layout {
            ComparisonLayout::Single(side) => {
                let only = comparison.source(side);
                (only, only)
            }
            ComparisonLayout::Shutter { .. } | ComparisonLayout::SideBySide => (comparison.left, comparison.right),
        };
        if path == IspPath::Viewfinder {
            let (left, right) = (left.viewfinder_side(), right.viewfinder_side());
            return if left == right { vec![left] } else { vec![left, right] };
        }
        // Вид «что убрано» считает та же сторона набора: второй цепочки V4 он не заводит.
        let (left, right) = (left.quality_side(), right.quality_side());
        let mut sides = if left == right { vec![left] } else { vec![left, right] };
        // Вид «Совмещение» строится по мозаике кадров: цепочка ISP ему не нужна.
        sides.retain(|side| side.alignment_display().is_none());
        sides
    }

    /// Стороны, нужные для сравнения и для приборов продукта (`scopes` — сторона, по которой они считаются): сторона
    /// приборов добавляется, если сравнение её не показывает (лишний Menon — цена приборов по невидимой стороне).
    pub(crate) fn needed_with_scopes(
        path: IspPath,
        comparison: &Comparison,
        scopes: Option<SideSource>,
    ) -> Vec<SideSource> {
        let mut sides = Self::needed(path, comparison);
        if path == IspPath::Quality
            && let Some(scope_side) = scopes
            && !sides.contains(&scope_side)
        {
            sides.push(scope_side);
        }
        sides
    }

    /// Различается ли работа кадра у двух сравнений: нужные стороны или срезы (порядок не важен). Разная работа —
    /// кадр надо пересчитать; та же — достаточно пересобрать картинку окна из уже посчитанного.
    pub(crate) fn work_differs(
        path: IspPath,
        before: &Comparison,
        after: &Comparison,
        scopes: Option<SideSource>,
    ) -> bool {
        fn same_set<T: PartialEq>(first: &[T], second: &[T]) -> bool {
            first.len() == second.len() && first.iter().all(|item| second.contains(item))
        }
        !same_set(
            &Self::needed_with_scopes(path, before, scopes),
            &Self::needed_with_scopes(path, after, scopes),
        ) || !same_set(&Self::removed_slots(path, before), &Self::removed_slots(path, after))
            || !same_set(&Self::count_slots(path, before), &Self::count_slots(path, after))
            || !same_set(
                &Self::alignment_displays(path, before),
                &Self::alignment_displays(path, after),
            )
    }

    /// Варианты вида «Совмещение», показанные в сравнении (без повторов; пусто на пути видоискателя). Они же — спрос:
    /// пока список пуст, совмещение не считается и не занимает память.
    pub(crate) fn alignment_displays(path: IspPath, comparison: &Comparison) -> Vec<AlignmentDisplay> {
        if path == IspPath::Viewfinder {
            return Vec::new();
        }
        let shown: Vec<SideSource> = match comparison.layout {
            ComparisonLayout::Single(side) => vec![comparison.source(side)],
            ComparisonLayout::Shutter { .. } | ComparisonLayout::SideBySide => vec![comparison.left, comparison.right],
        };
        let mut displays: Vec<AlignmentDisplay> = Vec::new();
        for display in shown.into_iter().filter_map(SideSource::alignment_display) {
            if !displays.contains(&display) {
                displays.push(display);
            }
        }
        displays
    }

    /// Наборы, чей вид «что убрано» показан в сравнении (без повторов; пусто на пути видоискателя).
    pub(crate) fn removed_slots(path: IspPath, comparison: &Comparison) -> Vec<SettingsSlot> {
        if path == IspPath::Viewfinder {
            return Vec::new();
        }
        let shown: Vec<SideSource> = match comparison.layout {
            ComparisonLayout::Single(side) => vec![comparison.source(side)],
            ComparisonLayout::Shutter { .. } | ComparisonLayout::SideBySide => vec![comparison.left, comparison.right],
        };
        let mut slots: Vec<SettingsSlot> = Vec::new();
        for slot in shown.into_iter().filter_map(SideSource::removed_slot) {
            if !slots.contains(&slot) {
                slots.push(slot);
            }
        }
        slots
    }

    /// Наборы, чей вид «Сложилось кадров» показан в сравнении (без повторов; пусто на пути видоискателя: карта
    /// видоискателя вдвое мельче по каждой стороне, чем кадр качественного пути, и шторку с ним не составить).
    pub(crate) fn count_slots(path: IspPath, comparison: &Comparison) -> Vec<SettingsSlot> {
        if path == IspPath::Viewfinder {
            return Vec::new();
        }
        let shown: Vec<SideSource> = match comparison.layout {
            ComparisonLayout::Single(side) => vec![comparison.source(side)],
            ComparisonLayout::Shutter { .. } | ComparisonLayout::SideBySide => vec![comparison.left, comparison.right],
        };
        let mut slots: Vec<SettingsSlot> = Vec::new();
        for slot in shown.into_iter().filter_map(SideSource::count_map_slot) {
            if !slots.contains(&slot) {
                slots.push(slot);
            }
        }
        slots
    }

    /// Из сторон — только те, у которых есть память стадий (наборы A и B): им нужен разбег на паузе.
    pub(crate) fn with_memory(sides: &[SideSource]) -> Vec<SideSource> {
        sides
            .iter()
            .copied()
            .filter(|side| *side != SideSource::Product)
            .collect()
    }

    /// Бросает все стороны (после сбоя кадра их состояние неизвестно): при следующем кадре они создаются заново,
    /// с текущими наборами, а память стадий начинается с нуля. Звать только когда GPU простаивает.
    pub(crate) fn discard_all(&mut self) {
        self.product = None;
        self.set_a = None;
        self.set_b = None;
        self.viewfinder = None;
        self.viewfinder_sets = [None, None];
        self.removed = [None, None];
        self.count_views = [None, None];
    }

    fn tracked(&self, source: SideSource) -> Option<&TrackedSide> {
        match source.quality_side() {
            SideSource::Product => self.product.as_ref(),
            SideSource::SetA => self.set_a.as_ref(),
            SideSource::SetB => self.set_b.as_ref(),
            SideSource::Removed(_) | SideSource::Alignment(_) | SideSource::CountMap(_) => None,
        }
    }

    fn plane_tracked_mut(&mut self, source: SideSource) -> Option<&mut TrackedPlaneSide> {
        set_index(source).and_then(|index| self.viewfinder_sets[index].as_mut())
    }

    fn tracked_mut(&mut self, source: SideSource) -> Option<&mut TrackedSide> {
        match source.quality_side() {
            SideSource::Product => self.product.as_mut(),
            SideSource::SetA => self.set_a.as_mut(),
            SideSource::SetB => self.set_b.as_mut(),
            SideSource::Removed(_) | SideSource::Alignment(_) | SideSource::CountMap(_) => None,
        }
    }
}

/// Номер набора стороны видоискателя (`None` — у источника её нет).
fn set_index(source: SideSource) -> Option<usize> {
    match source {
        SideSource::SetA => Some(0),
        SideSource::SetB => Some(1),
        SideSource::Product | SideSource::Removed(_) | SideSource::Alignment(_) | SideSource::CountMap(_) => None,
    }
}

/// Номер набора в массивах `[A, B]`.
fn slot_index(slot: SettingsSlot) -> usize {
    match slot {
        SettingsSlot::A => 0,
        SettingsSlot::B => 1,
    }
}

#[cfg(test)]
#[path = "sides_tests.rs"]
mod tests;
