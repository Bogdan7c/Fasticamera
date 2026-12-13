//! «Сводка шейдера» (flight-recorder 01a): несколько чисел на кадр по сетке зон, которые шейдерная стадия считает
//! сама и складывает в небольшой буфер; CPU читает их после fence слота (как время GPU) и отдаёт журналу.
//!
//! Механизм НЕ знает смысла чисел: стадия объявляет только имена полей ([`SummaryFields`]), а шейдер подключает
//! `shaders/shader_summary.glsl` (контракт раскладки и правил там). Что такое «клиппинг» или «яркость» — решает стадия
//! (например, видео-хвост `isp-vulkan`), здесь есть только зоны, сложение и чтение.
//!
//! # Части
//! * [`layout`] — чистая арифметика без Vulkan: сетка зон ([`SummaryGrid`]), имена полей ([`SummaryFields`]),
//!   форма dispatch ([`SummaryDispatchShape`]) и карта зон ([`SummaryZoneMap`]) — ЕДИНАЯ формула «зона ↔ прямоугольник»,
//!   по которой читатель (ПК-инструмент журнала) пересчитывает доли и средние;
//! * [`ShaderSummaryBuffers`] — по одному `HostBuffer` на слот кадра: заголовок и обнуление накопителей командой,
//!   барьеры, привязка для дескриптора, чтение после fence;
//! * [`SummaryReadout`] — приёмник чтения фиксированного размера, выделяется один раз.
//!
//! # Инварианты
//! * сводка не меняет картинку: это отдельный вариант шейдера (`*_summary.comp`), включение — выбором варианта;
//! * выключенный слой: нет вызова `record_begin` — нет буфера в дескрипторах, нет работы, нет чтения;
//! * слот с несобранной сводкой не «протекает» в следующий кадр: [`ShaderSummaryBuffers::record_begin`] и
//!   [`ShaderSummaryBuffers::note_not_submitted`] сбрасывают ожидание;
//! * чтение несобранного слота — отдельный результат [`SummaryCollect::NothingPending`], а не нулевая сводка.

mod buffers;
mod error;
mod layout;
mod readout;

pub use self::buffers::{
    ShaderSummaryBuffers, SummaryActivation, SummaryBegin, SummaryCollect, SummaryDiscard, SummaryStageWords,
};
pub use self::error::SummaryError;
pub use self::layout::{
    GroupCount2d, SUMMARY_ACCUMULATOR_OFFSET_WORDS, SUMMARY_FIRST_STAGE_WORD, SUMMARY_HEADER_WORDS, SUMMARY_MAX_FIELDS,
    SUMMARY_MAX_GRID_SIDE, SUMMARY_MAX_ZONES, SUMMARY_STAGE_WORDS, SummaryDispatchShape, SummaryFieldKind,
    SummaryFields, SummaryGrid, SummaryZoneMap, UnitExtent, UnitRect,
};
pub use self::readout::SummaryReadout;
