//! Ряды `--frames-out`: по строке JSONL на выходной кадр повтора, оба ряда рядом (журнал и повтор).
//!
//! Основа режима настройки (FR15): по этим строкам видно, как при других настройках изменилась поправка
//! относительно телефона.

use frame_journal::record::StabFrameRecord;
use serde::Serialize;

use crate::compare::FrameDiffs;

/// Одна строка `--frames-out`.
#[derive(Debug, Clone, Serialize)]
pub struct FrameRow {
    pub instance: u32,
    pub frame_id: u64,
    pub seq: u64,
    pub sensor_ns: i64,
    /// Кадр после прогрева, то есть участвует в сравнении.
    pub comparable: bool,
    /// Запись телефона, если она есть.
    pub journal: Option<StabFrameRecord>,
    /// Выход повтора.
    pub replay: StabFrameRecord,
    /// Разности (только у кадров, где есть и запись, и выход, и прогрев закончен).
    pub diffs: Option<FrameDiffs>,
}
