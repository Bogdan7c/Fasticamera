//! Стороны сравнения движка: какие цепочки GPU есть, какие кадры они видели и когда их памяти верить.
//!
//! # Правило памяти стороны
//! Память стадий стороны продолжается, только если сторона обработала предыдущий кадр серии. Сторона, которую
//! какое-то время не показывали (сравнение переключили), пропустила кадры: перед следующим кадром её память
//! сбрасывается. Так несовпавшее не подмешивается (инвариант 3 плана `denoise`), что бы ни делал пользователь.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use lab_stages::{MemoryReset, SettingsSet, StageId, StageMemoryState, StageRegistry};

use super::alignment_api::AlignmentDisplay;
use super::api::{Comparison, IspPath, SettingsSlot, SideSource};
use crate::gpu::mosaic_tap::TapDemand;
use crate::gpu::quality_side::{QualitySide, SideError};
use crate::gpu::removed_view::{RemovedView, RemovedViewError};
use crate::gpu::viewfinder_side::ViewfinderSide;
use crate::view::ComparisonLayout;

/// Сторона качественного пути и последний кадр, который она обработала.
struct TrackedSide {
    side: QualitySide,
    last_index: Option<u64>,
}

/// Все стороны движка для одного размера кадра.
pub(crate) struct Sides {
    extent: vk::Extent2D,
    product: Option<TrackedSide>,
    set_a: Option<TrackedSide>,
    set_b: Option<TrackedSide>,
    viewfinder: Option<ViewfinderSide>,
    settings: [SettingsSet; 2],
    /// Виды «что убрано» наборов A и B (создаются при первой нужде).
    removed: [Option<RemovedView>; 2],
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
            settings,
            removed: [None, None],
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
        self.settings[index] = settings;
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
        let (slot, settings) = match source.quality_side() {
            SideSource::Product => (&mut self.product, None),
            SideSource::SetA => (&mut self.set_a, Some(&self.settings[0])),
            SideSource::SetB => (&mut self.set_b, Some(&self.settings[1])),
            SideSource::Removed(_) | SideSource::Alignment(_) => return Err(SideError::NoPicture),
        };
        let tracked = match slot.take() {
            Some(tracked) => tracked,
            None => {
                let mut side = match settings {
                    None => QualitySide::product(context, extent)?,
                    Some(_) => QualitySide::with_stages(context, extent, registry)?,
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

    /// Готовит сторону к кадру `index`: память продолжается, только если сторона видела `index − 1` и движок
    /// не просит сброса.
    pub(crate) fn prepare_for_frame(&mut self, source: SideSource, index: u64, reset_requested: bool) {
        if let Some(tracked) = self.tracked_mut(source) {
            let continues = !reset_requested && index > 0 && tracked.last_index == Some(index - 1);
            if !continues {
                tracked.side.reset_memory(MemoryReset::Seek);
            }
        }
    }

    /// Сторона обработала кадр `index`.
    pub(crate) fn note_processed(&mut self, source: SideSource, index: u64) {
        if let Some(tracked) = self.tracked_mut(source) {
            tracked.last_index = Some(index);
        }
    }

    /// Сбросить память наборов (запрос пользователя): следующий кадр начнёт её заново.
    pub(crate) fn reset_all_memory(&mut self) {
        for tracked in [&mut self.set_a, &mut self.set_b].into_iter().flatten() {
            tracked.side.reset_memory(MemoryReset::Requested);
            tracked.last_index = None;
        }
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

    /// Память стадий наборов для окна.
    pub(crate) fn memory_report(&self) -> Vec<(SideSource, StageId, StageMemoryState)> {
        [SideSource::SetA, SideSource::SetB]
            .into_iter()
            .filter_map(|source| self.tracked(source).map(|tracked| (source, tracked)))
            .flat_map(|(source, tracked)| {
                tracked
                    .side
                    .memory_states()
                    .into_iter()
                    .map(move |(stage, state)| (source, stage, state))
            })
            .collect()
    }

    /// Какие стороны качественного пути нужны для сравнения (без повторов, слева направо). Одна сторона на всё
    /// окно — считается только она: вторая была бы лишним Menon на кадр.
    pub(crate) fn needed(path: IspPath, comparison: &Comparison) -> Vec<SideSource> {
        if path == IspPath::Viewfinder {
            return Vec::new();
        }
        let (left, right) = match comparison.layout {
            ComparisonLayout::Single(side) => {
                let only = comparison.source(side);
                (only, only)
            }
            ComparisonLayout::Shutter { .. } | ComparisonLayout::SideBySide => (comparison.left, comparison.right),
        };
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
        self.removed = [None, None];
    }

    fn tracked(&self, source: SideSource) -> Option<&TrackedSide> {
        match source.quality_side() {
            SideSource::Product => self.product.as_ref(),
            SideSource::SetA => self.set_a.as_ref(),
            SideSource::SetB => self.set_b.as_ref(),
            SideSource::Removed(_) | SideSource::Alignment(_) => None,
        }
    }

    fn tracked_mut(&mut self, source: SideSource) -> Option<&mut TrackedSide> {
        match source.quality_side() {
            SideSource::Product => self.product.as_mut(),
            SideSource::SetA => self.set_a.as_mut(),
            SideSource::SetB => self.set_b.as_mut(),
            SideSource::Removed(_) | SideSource::Alignment(_) => None,
        }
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
mod tests {
    use super::*;
    use crate::view::Side;

    #[test]
    fn single_layout_needs_only_the_shown_side_and_warmup_skips_the_product() {
        let only_a = Comparison {
            layout: ComparisonLayout::Single(Side::Right),
            ..Comparison::before_after()
        };
        assert_eq!(Sides::needed(IspPath::Quality, &only_a), vec![SideSource::SetA]);
        assert_eq!(
            Sides::needed(IspPath::Quality, &Comparison::before_after()),
            vec![SideSource::Product, SideSource::SetA]
        );
        let same = Comparison {
            left: SideSource::SetB,
            right: SideSource::SetB,
            layout: ComparisonLayout::SideBySide,
        };
        assert_eq!(Sides::needed(IspPath::Quality, &same), vec![SideSource::SetB]);
        assert!(Sides::needed(IspPath::Viewfinder, &Comparison::before_after()).is_empty());
        assert_eq!(
            Sides::with_memory(&[SideSource::Product, SideSource::SetA, SideSource::SetB]),
            vec![SideSource::SetA, SideSource::SetB]
        );
    }

    #[test]
    fn work_differs_when_the_computed_sides_or_slices_change_even_for_the_same_pair() {
        let single = |side| Comparison {
            left: SideSource::SetA,
            right: SideSource::Removed(SettingsSlot::A),
            layout: ComparisonLayout::Single(side),
        };
        // Та же пара, но срез нужен только когда показан вид «что убрано».
        assert!(Sides::work_differs(
            IspPath::Quality,
            &single(Side::Left),
            &single(Side::Right),
            None
        ));
        assert!(!Sides::work_differs(
            IspPath::Quality,
            &single(Side::Left),
            &single(Side::Left),
            None
        ));
        // Шторка и «рядом» с теми же сторонами: заново считать нечего.
        let shutter = Comparison::two_sets(ComparisonLayout::Shutter { split: 0.3 });
        let side_by_side = Comparison::two_sets(ComparisonLayout::SideBySide);
        assert!(!Sides::work_differs(IspPath::Quality, &shutter, &side_by_side, None));
        // Порядок сторон не важен.
        let swapped = Comparison {
            left: SideSource::SetB,
            right: SideSource::SetA,
            layout: ComparisonLayout::SideBySide,
        };
        assert!(!Sides::work_differs(IspPath::Quality, &side_by_side, &swapped, None));
    }

    #[test]
    fn the_alignment_view_needs_no_isp_side_but_changes_the_work_when_shown_or_left() {
        use super::AlignmentDisplay;
        let aligned = Comparison {
            left: SideSource::Product,
            right: SideSource::Alignment(AlignmentDisplay::Aligned),
            layout: ComparisonLayout::Single(Side::Right),
        };
        assert!(Sides::needed(IspPath::Quality, &aligned).is_empty());
        assert_eq!(
            Sides::alignment_displays(IspPath::Quality, &aligned),
            vec![AlignmentDisplay::Aligned]
        );
        assert!(Sides::alignment_displays(IspPath::Viewfinder, &aligned).is_empty());
        // Шторка из двух вариантов: оба в спросе, без повторов.
        let shutter = Comparison {
            left: SideSource::Alignment(AlignmentDisplay::Unaligned),
            right: SideSource::Alignment(AlignmentDisplay::Aligned),
            layout: ComparisonLayout::Shutter { split: 0.5 },
        };
        assert_eq!(Sides::alignment_displays(IspPath::Quality, &shutter).len(), 2);
        // Включение вида на паузе обязано пересчитать кадр (иначе пересборка не найдёт картинки), смена варианта — тоже.
        assert!(Sides::work_differs(
            IspPath::Quality,
            &Comparison::before_after(),
            &aligned,
            None
        ));
        assert!(Sides::work_differs(IspPath::Quality, &aligned, &shutter, None));
        let same_again = Comparison {
            layout: ComparisonLayout::SideBySide,
            ..shutter
        };
        assert!(!Sides::work_differs(IspPath::Quality, &shutter, &same_again, None));
    }
}
