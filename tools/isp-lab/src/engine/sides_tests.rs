//! Тесты сторон: какие стороны нужны сравнению, когда работа кадра меняется.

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
    // Видоискатель: продукт — слитый проход, набор — видоискатель из плоскости со стадиями.
    assert_eq!(
        Sides::needed(IspPath::Viewfinder, &Comparison::before_after()),
        vec![SideSource::Product, SideSource::SetA]
    );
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
