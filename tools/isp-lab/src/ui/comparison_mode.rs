//! Режимы сравнения, как их видит человек в панели, и их перевод в [`Comparison`] для движка.

use crate::engine::api::{Comparison, SideSource};
use crate::view::{ComparisonLayout, Side};

/// Режим сравнения из панели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComparisonMode {
    /// Один набор: слева продукт без стадий («до»), справа набор A («после»), шторка.
    BeforeAfter,
    /// Два набора, шторка: A слева, B справа.
    TwoSetsShutter,
    /// Два набора рядом.
    TwoSetsSideBySide,
    /// Только набор A на всё окно.
    OnlySetA,
}

/// Подписи сторон для углов кадра и пробы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SideLabels {
    /// Левая сторона.
    pub(super) left: &'static str,
    /// Правая сторона.
    pub(super) right: &'static str,
}

impl ComparisonMode {
    /// Все режимы в порядке показа.
    pub(super) const ALL: [Self; 4] = [
        Self::BeforeAfter,
        Self::TwoSetsShutter,
        Self::TwoSetsSideBySide,
        Self::OnlySetA,
    ];

    /// Подпись в панели.
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::BeforeAfter => "До / после",
            Self::TwoSetsShutter => "Два набора: шторка",
            Self::TwoSetsSideBySide => "Два набора: рядом",
            Self::OnlySetA => "Только набор A",
        }
    }

    /// Подсказка к режиму.
    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::BeforeAfter => "Слева — продукт без стадий, справа — набор A. Границу шторки можно двигать мышью.",
            Self::TwoSetsShutter => "Слева набор A, справа набор B. Границу шторки можно двигать мышью.",
            Self::TwoSetsSideBySide => "Набор A и набор B рядом, один и тот же участок кадра.",
            Self::OnlySetA => "Только набор A, без сравнения.",
        }
    }

    /// Участвует ли набор B в картинке.
    pub(super) fn uses_set_b(self) -> bool {
        matches!(self, Self::TwoSetsShutter | Self::TwoSetsSideBySide)
    }

    /// Есть ли у режима шторка, которую двигают мышью.
    pub(super) fn has_shutter(self) -> bool {
        matches!(self, Self::BeforeAfter | Self::TwoSetsShutter)
    }

    /// Подписи сторон.
    pub(super) fn side_labels(self) -> SideLabels {
        match self {
            Self::BeforeAfter => SideLabels {
                left: "до",
                right: "после",
            },
            Self::TwoSetsShutter | Self::TwoSetsSideBySide => SideLabels { left: "A", right: "B" },
            Self::OnlySetA => SideLabels {
                left: "—", right: "A"
            },
        }
    }

    /// Сравнение для движка; `split` — положение шторки (доля ширины), если у режима она есть.
    pub(super) fn comparison(self, split: f32) -> Comparison {
        match self {
            Self::BeforeAfter => Comparison {
                left: SideSource::Product,
                right: SideSource::SetA,
                layout: ComparisonLayout::Shutter { split },
            },
            Self::TwoSetsShutter => Comparison::two_sets(ComparisonLayout::Shutter { split }),
            Self::TwoSetsSideBySide => Comparison::two_sets(ComparisonLayout::SideBySide),
            Self::OnlySetA => Comparison {
                // Левая сторона не показывается, и движок её не считает (`Sides::needed` смотрит на раскладку).
                left: SideSource::Product,
                right: SideSource::SetA,
                layout: ComparisonLayout::Single(Side::Right),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mode_maps_to_the_expected_sources_and_layout() {
        let before_after = ComparisonMode::BeforeAfter.comparison(0.3);
        assert_eq!(before_after.left, SideSource::Product);
        assert_eq!(before_after.right, SideSource::SetA);
        assert_eq!(before_after.layout, ComparisonLayout::Shutter { split: 0.3 });

        let two = ComparisonMode::TwoSetsShutter.comparison(0.7);
        assert_eq!((two.left, two.right), (SideSource::SetA, SideSource::SetB));
        assert_eq!(two.layout, ComparisonLayout::Shutter { split: 0.7 });

        let side_by_side = ComparisonMode::TwoSetsSideBySide.comparison(0.7);
        assert_eq!(side_by_side.layout, ComparisonLayout::SideBySide);

        let only_a = ComparisonMode::OnlySetA.comparison(0.7);
        assert_eq!(only_a.layout, ComparisonLayout::Single(Side::Right));
        assert_eq!(only_a.source(Side::Right), SideSource::SetA);
    }

    #[test]
    fn set_b_and_shutter_flags_match_the_layouts() {
        let flags: Vec<(bool, bool)> = ComparisonMode::ALL
            .iter()
            .map(|mode| (mode.uses_set_b(), mode.has_shutter()))
            .collect();
        assert_eq!(flags, [(false, true), (true, true), (true, false), (false, false)]);
        assert_eq!(ComparisonMode::BeforeAfter.side_labels().right, "после");
        assert_eq!(ComparisonMode::TwoSetsSideBySide.side_labels().left, "A");
    }
}
