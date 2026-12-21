//! Описание камеры из сцены («капля») как источник метаданных для разбора характеристик.
//!
//! Разбирает его тот же код, что и на телефоне ([`parse_characteristics`]); здесь только перекладывание типов.
//! Вендорских ИМЁН в капле нет (есть лишь номера, а номера выдаёт устройство по имени), поэтому родная мозаика
//! сенсора честно «неизвестна»: угадывать номер тега нельзя.

use std::collections::HashMap;

use camera_android::characteristics::{CharacteristicsError, ParsedCharacteristics, parse_characteristics};
use camera_android::entry::{EntryLookup, EntryValue, MetadataSource};
use camera_android::tags::Tag;
use camera_contract::capabilities::Rational;
use camera_contract::raw_format::NativeMosaic;
use camera_contract::raw_metadata::{BlobEntry, BlobError, EntryType, RawMetadataBlob};

/// Почему описание камеры не стало возможностями.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DescriptionParseError {
    #[error("капля описания: {0}")]
    Blob(#[from] BlobError),
    #[error("характеристики: {0}")]
    Characteristics(#[from] CharacteristicsError),
}

struct BlobMetadata(HashMap<u32, EntryValue>);

impl MetadataSource for BlobMetadata {
    fn entry(&self, tag: Tag) -> EntryLookup {
        self.0
            .get(&tag.code)
            .map_or(EntryLookup::Absent, |value| EntryLookup::Present(value.clone()))
    }
}

/// Разбирает описание камеры; порча капли — ошибка целиком, а не молча урезанный набор ключей.
pub fn parse_description(description: &[u8]) -> Result<ParsedCharacteristics, DescriptionParseError> {
    let mut entries = HashMap::new();
    for entry in RawMetadataBlob::parse(description)?.entries() {
        let entry = entry?;
        entries.insert(entry.tag, value_of(&entry));
    }
    Ok(parse_characteristics(&BlobMetadata(entries), NativeMosaic::Unknown)?)
}

/// Значения записи: длины уже проверил разборщик капли, поэтому куски ровные.
fn value_of(entry: &BlobEntry<'_>) -> EntryValue {
    let payload = entry.payload;
    match entry.kind {
        EntryType::Byte => EntryValue::Bytes(payload.to_vec()),
        EntryType::Int32 => EntryValue::Int32s(chunks(payload, i32::from_le_bytes)),
        EntryType::Float => EntryValue::Floats(chunks(payload, f32::from_le_bytes)),
        EntryType::Int64 => EntryValue::Int64s(chunks(payload, i64::from_le_bytes)),
        EntryType::Double => EntryValue::Doubles(chunks(payload, f64::from_le_bytes)),
        EntryType::Rational => EntryValue::Rationals(chunks(payload, |bytes: [u8; 8]| {
            let [a, b, c, d, e, f, g, h] = bytes;
            Rational {
                numerator: i32::from_le_bytes([a, b, c, d]),
                denominator: i32::from_le_bytes([e, f, g, h]),
            }
        })),
    }
}

fn chunks<const WIDTH: usize, Value>(payload: &[u8], convert: impl Fn([u8; WIDTH]) -> Value) -> Vec<Value> {
    payload.as_chunks::<WIDTH>().0.iter().copied().map(convert).collect()
}
