//! Сводка шейдера в журнале (сессия 01a): словарь сетки зон и запись `shader_summary`.
//!
//! Журнал не знает смысла чисел сводки: стадия сама называет свои поля, а журнал только раскладывает числа
//! по зонам и пишет строку. Карта модуля:
//! - [`grid`] — размер сетки зон (из настройки владельца) и его проверка;
//! - [`record`] — запись сводки фиксированного размера: идёт по отдельной полосе приёмника без аллокаций;
//! - `line` — компактная форма записи на стороне потока записи (в предыстории и при выводе строки JSON).
//!
//! Раскладка чисел одной записи — «зона за зоной»: слово поля `f` зоны `z` лежит под номером
//! `z * число_полей + f`, а сама зона `z = строка * колонок + колонка`. В строке журнала числа отдаются по
//! полям (`zones.<поле>` — массив по зонам в том же порядке), так читать их на ПК проще.

pub mod grid;
mod line;
pub mod record;

#[cfg(test)]
mod tests;

pub use grid::{JournalSummaryGrid, SummaryGridError, SummaryGridSide};
pub(crate) use line::{ShaderSummaryLine, StampedSummary};
pub use record::{
    MAX_SUMMARY_FIELDS, MAX_SUMMARY_WORDS, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey, SummaryShape,
    SummaryShapeError, SummaryUnit,
};
