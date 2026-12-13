//! `stab_grid`: полная сетка искажения кадра — ровно то, что ушло в шейдер (FR30).
//!
//! Пишется только при включённой «полной сетке» (`header.stab_full_grid`): около +18 МБ журнала в минуту в 1080p60.

use serde::{Deserialize, Serialize};

use super::bounded::BoundedSeq;
use super::error::StabRecordError;

/// Наибольшая сетка записи по каждой стороне, узлов. 17 — умолчание стабилизатора (`GridDimensions::default`).
///
/// Конфиг стабилизатора допускает сетку до 65×65, но тогда каждое место полосы стало бы весить ~34 КБ вместо
/// ~2,4 КБ ради режима, которого в продукте нет. Сетка крупнее ёмкости не обрезается молча: сборка записи
/// возвращает [`StabRecordError::GridTooLarge`], потеря считается и видна в итоге журнала.
pub const STAB_GRID_SIDE_CAPACITY: u32 = 17;
/// Ёмкость записи в узлах.
pub const STAB_GRID_NODE_CAPACITY: usize = (STAB_GRID_SIDE_CAPACITY * STAB_GRID_SIDE_CAPACITY) as usize;
/// Ёмкость записи в числах: две текстурные координаты `(u, v)` на узел.
pub const STAB_GRID_VALUE_CAPACITY: usize = STAB_GRID_NODE_CAPACITY * 2;

/// Запись `stab_grid`. Узлы по строкам, на узел пара `(u, v)`; в JSON — плоский массив `uv`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StabGridRecord {
    instance: u32,
    frame_id: u64,
    seq: u64,
    sensor_ns: i64,
    cols: u32,
    rows: u32,
    uv: BoundedSeq<f32, STAB_GRID_VALUE_CAPACITY>,
}

impl StabGridRecord {
    /// Собирает запись. `uv` — `cols × rows × 2` чисел по строкам. Сетка крупнее ёмкости или число значений не
    /// сходится с формой — ошибка.
    pub fn new(
        instance: u32,
        frame_id: u64,
        seq: u64,
        sensor_ns: i64,
        cols: u32,
        rows: u32,
        uv: &[f32],
    ) -> Result<Self, StabRecordError> {
        validate_shape(cols, rows, uv.len())?;
        Ok(Self {
            instance,
            frame_id,
            seq,
            sensor_ns,
            cols,
            rows,
            uv: BoundedSeq::new(uv).map_err(|exceeded| StabRecordError::GridTooLarge {
                columns: cols,
                rows,
                capacity_nodes: exceeded.capacity / 2,
            })?,
        })
    }

    pub fn instance(&self) -> u32 {
        self.instance
    }

    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn sensor_ns(&self) -> i64 {
        self.sensor_ns
    }

    /// Колонок узлов.
    pub fn columns(&self) -> u32 {
        self.cols
    }

    /// Строк узлов.
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Координаты `(u, v)` узлов по строкам, плоским срезом.
    pub fn uv(&self) -> &[f32] {
        self.uv.as_slice()
    }
}

/// Форма сетки согласована с числом значений и влезает в запись.
fn validate_shape(cols: u32, rows: u32, value_count: usize) -> Result<(), StabRecordError> {
    if cols > STAB_GRID_SIDE_CAPACITY || rows > STAB_GRID_SIDE_CAPACITY {
        return Err(StabRecordError::GridTooLarge {
            columns: cols,
            rows,
            capacity_nodes: STAB_GRID_NODE_CAPACITY,
        });
    }
    let expected = (cols as usize) * (rows as usize) * 2;
    if cols == 0 || rows == 0 || value_count != expected {
        return Err(StabRecordError::GridShape {
            columns: cols,
            rows,
            expected,
            actual: value_count,
        });
    }
    Ok(())
}

/// Форма записи в JSON при чтении: форма сверяется с числом значений до того, как запись станет значением.
#[derive(Deserialize)]
struct StabGridWire {
    instance: u32,
    frame_id: u64,
    seq: u64,
    sensor_ns: i64,
    cols: u32,
    rows: u32,
    uv: BoundedSeq<f32, STAB_GRID_VALUE_CAPACITY>,
}

impl<'de> Deserialize<'de> for StabGridRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let wire = StabGridWire::deserialize(deserializer)?;
        validate_shape(wire.cols, wire.rows, wire.uv.len()).map_err(D::Error::custom)?;
        Ok(Self {
            instance: wire.instance,
            frame_id: wire.frame_id,
            seq: wire.seq,
            sensor_ns: wire.sensor_ns,
            cols: wire.cols,
            rows: wire.rows,
            uv: wire.uv,
        })
    }
}
