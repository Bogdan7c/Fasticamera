//! Размеры записей полосы `three_a` и границы встроенного списка поправок.

use std::mem::size_of;

use super::*;
use crate::record::QueuedRecord;

/// Размер значения полосы закреплён: запись горячего пути — `Copy` без кучи, а ёмкость полосы
/// (`DEFAULT_THREE_A_QUEUE_CAPACITY` мест) считана на эту величину. Рост записи — осознанное решение, а не побочный
/// эффект нового поля (E38). Сейчас 304 байта (самая крупная запись — `ae_request` с шестью поправками); предел
/// с небольшим запасом.
const THREE_A_RECORD_SIZE_LIMIT: usize = 320;

#[test]
fn lane_record_has_a_pinned_upper_bound_and_the_base_queue_did_not_grow() {
    assert!(
        size_of::<ThreeARecord>() <= THREE_A_RECORD_SIZE_LIMIT,
        "ThreeARecord вырос до {} байт",
        size_of::<ThreeARecord>()
    );
    assert!(
        size_of::<StampedThreeA>() <= THREE_A_RECORD_SIZE_LIMIT + 16, // метка времени и сквозной номер `n`
        "StampedThreeA вырос до {} байт",
        size_of::<StampedThreeA>()
    );
    // В основной очереди лежит только `Box` на тело вида: запись очереди остаётся прежнего размера.
    assert_eq!(size_of::<QueuedRecord>(), 96);
    assert!(
        size_of::<ThreeALine>() <= 16,
        "ThreeALine вырос до {} байт",
        size_of::<ThreeALine>()
    );
}

#[test]
fn the_adjustment_list_refuses_one_more_than_its_capacity_and_keeps_what_it_has() {
    let adjustment = AeAdjustment {
        parameter: AdjustedParameter::Shutter,
        requested: 1.0,
        applied: 2.0,
        cause: AdjustmentCause::LimitedByFrameDuration,
    };
    let mut list: InlineList<AeAdjustment, AE_ADJUSTMENT_CAPACITY> = InlineList::new();
    for _ in 0..AE_ADJUSTMENT_CAPACITY {
        list.push(adjustment).unwrap();
    }
    let error = list.push(adjustment).unwrap_err();
    assert_eq!(error.capacity, AE_ADJUSTMENT_CAPACITY);
    assert_eq!(error.requested, AE_ADJUSTMENT_CAPACITY + 1);
    assert_eq!(list.len(), AE_ADJUSTMENT_CAPACITY, "список не изменился после отказа");
    assert_eq!(list.iter().count(), AE_ADJUSTMENT_CAPACITY);
}

#[test]
fn an_empty_adjustment_list_reads_back_from_an_empty_array() {
    let list: InlineList<AeAdjustment, AE_ADJUSTMENT_CAPACITY> = serde_json::from_str("[]").unwrap();
    assert!(list.is_empty());
    let one = r#"{"parameter":"iso","requested":1.0,"applied":1.0,"cause":"below_camera_range"}"#;
    let too_many = format!("[{}]", [one; AE_ADJUSTMENT_CAPACITY + 1].join(","));
    assert!(serde_json::from_str::<InlineList<AeAdjustment, AE_ADJUSTMENT_CAPACITY>>(&too_many).is_err());
}
