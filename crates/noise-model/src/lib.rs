//! Модель шума сенсора — единственный владелец ответа «какова дисперсия этого отсчёта»
//! (план denoise, сессия 03, инвариант 4: пороги шумодава считаются от модели шума).
//!
//! # Модель
//! Camera2 `SENSOR_NOISE_PROFILE` и DNG `NoiseProfile` описывают шум СЫРОГО отсчёта:
//! ```text
//! σ²(x) = S·x + O
//! ```
//! где `x` — нормированный сигнал (после вычитания чёрного, делённый на «белый − чёрный»), `S` —
//! дробовой (фотонный) член, `O` — шум чтения. Пара `(S, O)` своя у каждой из четырёх позиций
//! квадрата 2×2 буфера ([`QuadPosition`]).
//!
//! Дробового шума у отрицательного сигнала нет: после вычитания чёрного отсчёт может уйти ниже нуля
//! из-за шума чтения, но фотонов под чёрным не бывает. Поэтому дробовой член везде считается от
//! `max(x, 0)`, а у отрицательного сигнала остаётся только шум чтения `O`.
//!
//! # Усиление
//! Если отсчёту после съёмки применили усиление `g` (виньетирование, баланс белого, что угодно),
//! `y = g·x`, и шум умножился на то же `g`:
//! ```text
//! σ²(y) = g²·σ²(y/g) = g²·(S·y/g + O) = g·S·y + g²·O
//! ```
//! При `g = 1` формула возвращает исходную модель. Подставлять нужно усиление, действительно
//! применённое к ЭТОМУ отсчёту (с учётом силы коррекции).
//!
//! # Границы
//! * Модуль знает только словарь `camera-contract` (профиль шума кадра) и не знает своих потребителей:
//!   ни временного/пространственного слоя, ни ISP, ни стенда.
//! * Откуда взялась модель — отдельный вопрос ([`source`]): источник сообщает различимый исход,
//!   а что делать без модели — решает потребитель.

pub mod frame_source;
pub mod model;
pub mod source;
pub mod table;
pub mod table_format;
pub mod units;

pub use frame_source::{FrameNoiseFacts, NoModelReason, NoiseModelOutcome, NoiseModelSource};
pub use model::{ChannelNoise, InvalidChannelNoise, NoiseModel};
pub use source::{
    InvalidPlausibility, NoiseModelProvenance, NoiseModelResolution, ProfilePlausibility, ProfileRejection,
    RejectionReason, resolve_phone_profile,
};
pub use table::{
    CameraNoiseCurve, DeviceIdentity, DeviceNoiseTable, IsoPoint, TableFit, TableInvariantError, TableLookup,
    TableProvenance,
};
pub use table_format::{TABLE_NORMALIZATION, TABLE_SCHEMA, TableParseError, TableWriteError};
pub use units::{
    AppliedGain, InvalidAveragingFactor, InvalidGain, InvalidSignal, NoiseField, NoiseVariance, NormalizedSignal,
    QuadPosition, SampleAveragingFactor,
};
