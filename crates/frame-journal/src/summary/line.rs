//! Строка `shader_summary` и её компактная форма на стороне потока записи.

use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};

use super::record::{ShaderSummaryRecord, SummaryUnit};
use crate::record::StaticLabel;

/// Запись полосы сводок вместе с меткой момента отдачи (BOOTTIME, нс). Едет по полосе целиком (`Copy`).
#[derive(Clone, Copy)]
pub(crate) struct StampedSummary {
    pub timestamp_ns: u64,
    pub ordinal: crate::ordinal::JournalOrdinal,
    pub record: ShaderSummaryRecord,
}

impl crate::record::StampedLaneRecord for StampedSummary {
    fn ordinal(&self) -> crate::ordinal::JournalOrdinal {
        self.ordinal
    }

    fn frame_key(&self) -> Option<crate::record::FrameKey> {
        let key = self.record.frame();
        Some(crate::record::FrameKey {
            seq: key.seq,
            sensor_ns: key.sensor_ns,
        })
    }
}

/// Строка сводки `{"k":"shader_summary",...}`. Внутренний тег `k` — как у остальных видов журнала.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub(crate) enum ShaderSummaryLine {
    ShaderSummary(ShaderSummaryBody),
}

/// Поля строки сводки. Порядок полей = порядок ключей в JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ShaderSummaryBody {
    seq: u64,
    sensor_ns: i64,
    slot: u32,
    stage: StaticLabel,
    variant: StaticLabel,
    unit: SummaryUnit,
    /// Эффективная сетка `[колонки, строки]`.
    grid: [u32; 2],
    /// Размер выхода `[ширина, высота]`.
    extent: [u32; 2],
    /// Размер рабочей группы `[ширина, высота]`.
    group: [u32; 2],
    zones: ZoneColumns,
}

/// Числа зон по полям. Хранит только занятую часть слов в раскладке «зона за зоной».
#[derive(Debug, Clone, PartialEq)]
struct ZoneColumns {
    field_names: &'static [&'static str],
    words: Box<[u32]>,
}

impl ShaderSummaryLine {
    pub(crate) fn from_record(record: &ShaderSummaryRecord) -> Self {
        let frame = record.frame();
        let shape = record.shape();
        Self::ShaderSummary(ShaderSummaryBody {
            seq: frame.seq,
            sensor_ns: frame.sensor_ns,
            slot: frame.slot,
            stage: shape.stage,
            variant: shape.variant,
            unit: shape.unit,
            grid: [shape.grid.columns().get(), shape.grid.rows().get()],
            extent: shape.extent.as_pair(),
            group: shape.group.as_pair(),
            zones: ZoneColumns {
                field_names: shape.field_names,
                words: record.zone_words().into(),
            },
        })
    }
}

impl Serialize for ZoneColumns {
    /// Объект «поле → массив по зонам»: из раскладки «зона за зоной» поле `f` берётся шагом «число полей».
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let field_count = self.field_names.len();
        let mut map = serializer.serialize_map(Some(field_count))?;
        for (field_index, name) in self.field_names.iter().enumerate() {
            let per_zone = self.words.iter().skip(field_index).step_by(field_count);
            map.serialize_entry(name, &CollectedSeq(per_zone.clone()))?;
        }
        map.end()
    }
}

/// Обёртка, превращающая итератор в JSON-массив без промежуточного `Vec`.
struct CollectedSeq<I>(I);

impl<'a, I: Iterator<Item = &'a u32> + Clone> Serialize for CollectedSeq<I> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.clone())
    }
}
