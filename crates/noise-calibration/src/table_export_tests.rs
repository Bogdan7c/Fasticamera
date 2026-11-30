//! Тесты даты и разбора устройства; запись таблицы проверяется сквозным тестом `tests/device_table.rs`.

use super::*;

#[test]
fn civil_date_matches_known_epoch_points() {
    assert_eq!(civil_date(0), "1970-01-01");
    // 2000-02-29 12:00 UTC (високосный день).
    assert_eq!(civil_date(951_825_600_000), "2000-02-29");
    // Время из реальных серий: 1795978201522 мс = 2026-11-29.
    assert_eq!(civil_date(1_795_978_201_522), "2026-11-29");
}

#[test]
fn device_is_split_into_manufacturer_and_model_and_garbage_is_rejected() {
    let device = device_identity("OnePlus CPH2447").unwrap();
    assert_eq!(device.manufacturer, "OnePlus");
    assert_eq!(device.model, "CPH2447");
    assert!(device_identity("OnePlus").is_err());
    assert!(device_identity("").is_err());
}
