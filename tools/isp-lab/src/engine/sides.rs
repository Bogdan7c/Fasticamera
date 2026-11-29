//! Стороны сравнения движка: какие цепочки GPU есть, какие кадры они видели и когда их памяти верить.
//!
//! # Правило памяти стороны
//! Память стадий стороны продолжается, только если сторона обработала предыдущий кадр серии. Сторона, которую
//! какое-то время не показывали (сравнение переключили), пропустила кадры: перед следующим кадром её память
//! сбрасывается. Так несовпавшее не подмешивается (инвариант 3 плана `denoise`), что бы ни делал пользователь.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use lab_stages::{MemoryReset, SettingsSet, StageId, StageMemoryState, StageRegistry};

use super::api::{Comparison, IspPath, SettingsSlot, SideSource};
use crate::gpu::quality_side::{QualitySide, SideError};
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
        }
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
        let (slot, settings) = match source {
            SideSource::Product => (&mut self.product, None),
            SideSource::SetA => (&mut self.set_a, Some(&self.settings[0])),
            SideSource::SetB => (&mut self.set_b, Some(&self.settings[1])),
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
        if left == right { vec![left] } else { vec![left, right] }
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
    }

    fn tracked(&self, source: SideSource) -> Option<&TrackedSide> {
        match source {
            SideSource::Product => self.product.as_ref(),
            SideSource::SetA => self.set_a.as_ref(),
            SideSource::SetB => self.set_b.as_ref(),
        }
    }

    fn tracked_mut(&mut self, source: SideSource) -> Option<&mut TrackedSide> {
        match source {
            SideSource::Product => self.product.as_mut(),
            SideSource::SetA => self.set_a.as_mut(),
            SideSource::SetB => self.set_b.as_mut(),
        }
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
}
