use super::{TABLE_SCHEMA, TableParseError};
use crate::table::tests::{camera, device, sample_table};
use crate::table::{DeviceNoiseTable, TableInvariantError};

/// Корректный файл как JSON-значение: тесты портят по одному полю.
fn valid_json() -> serde_json::Value {
    serde_json::from_str(&sample_table().to_json().unwrap()).unwrap()
}

fn parse(value: &serde_json::Value) -> Result<DeviceNoiseTable, TableParseError> {
    DeviceNoiseTable::parse(&value.to_string(), &device())
}

#[test]
fn write_then_read_gives_the_original_table() {
    let original = sample_table();
    let json = original.to_json().unwrap();
    assert!(json.contains(TABLE_SCHEMA) && json.ends_with('\n'));
    assert_eq!(DeviceNoiseTable::parse(&json, &device()).unwrap(), original);
    // Равенство дисперсий не зависит от потери бит: ответ на ISO у прочитанной таблицы такой же.
    let reread = DeviceNoiseTable::parse(&json, &device()).unwrap();
    assert_eq!(reread.noise_at(&camera("2"), 250), original.noise_at(&camera("2"), 250));
}

#[test]
fn schema_mismatch_is_its_own_error() {
    let mut value = valid_json();
    value["schema"] = "fasticamera.noise-table/2".into();
    assert_eq!(
        parse(&value),
        Err(TableParseError::SchemaMismatch {
            found: "fasticamera.noise-table/2".to_owned()
        })
    );
}

#[test]
fn another_device_is_its_own_error() {
    let mut value = valid_json();
    value["device"]["model"] = "PJZ110".into();
    assert!(
        matches!(parse(&value), Err(TableParseError::DeviceMismatch { found_model, .. }) if found_model == "PJZ110")
    );
}

#[test]
fn normalization_and_quantization_are_checked_values() {
    let mut value = valid_json();
    value["normalization"] = "raw_counts".into();
    assert_eq!(
        parse(&value),
        Err(TableParseError::UnsupportedNormalization {
            found: "raw_counts".to_owned()
        })
    );
    let mut value = valid_json();
    value["includes_quantization"] = false.into();
    assert_eq!(parse(&value), Err(TableParseError::QuantizationNotIncluded));
}

#[test]
fn unknown_and_missing_fields_and_garbage_are_malformed() {
    let mut value = valid_json();
    value["extra"] = 1.into();
    assert!(matches!(parse(&value), Err(TableParseError::Malformed(_))));
    let mut value = valid_json();
    value["cameras"][0]["points"][0]["channels"][0]["bonus"] = 1.into();
    assert!(matches!(parse(&value), Err(TableParseError::Malformed(_))));
    let mut value = valid_json();
    value.as_object_mut().unwrap().remove("provenance");
    assert!(matches!(parse(&value), Err(TableParseError::Malformed(_))));
    assert!(matches!(
        DeviceNoiseTable::parse("не json", &device()),
        Err(TableParseError::Malformed(_))
    ));
    // Три канала вместо четырёх.
    let mut value = valid_json();
    value["cameras"][0]["points"][0]["channels"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(matches!(parse(&value), Err(TableParseError::Malformed(_))));
}

#[test]
fn invariants_surface_as_invalid_with_their_own_variant() {
    let mut value = valid_json();
    value["cameras"][0]["points"][1]["iso"] = 100.into();
    assert!(matches!(
        parse(&value),
        Err(TableParseError::Invalid(TableInvariantError::IsoNotIncreasing {
            previous: 100,
            next: 100,
            ..
        }))
    ));
    let mut value = valid_json();
    let first = value["cameras"][0].clone();
    value["cameras"].as_array_mut().unwrap().push(first);
    assert!(matches!(
        parse(&value),
        Err(TableParseError::Invalid(TableInvariantError::DuplicateCamera { .. }))
    ));
    let mut value = valid_json();
    value["cameras"][0]["points"][0]["channels"][1]["shot"] = (-1.0).into();
    assert!(matches!(
        parse(&value),
        Err(TableParseError::Invalid(TableInvariantError::BadCoefficient {
            iso: 100,
            ..
        }))
    ));
    let mut value = valid_json();
    value["cameras"][0]["points"] = serde_json::json!([]);
    assert!(matches!(
        parse(&value),
        Err(TableParseError::Invalid(TableInvariantError::NoPoints { .. }))
    ));
    let mut value = valid_json();
    value["cameras"][0]["points"][0]["channels"][0]["shot"] = 0.0.into();
    assert!(matches!(
        parse(&value),
        Err(TableParseError::Invalid(TableInvariantError::ZeroShotNoise { .. }))
    ));
}
