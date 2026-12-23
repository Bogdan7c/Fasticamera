//! Темп «как на телефоне» для обмена «вопрос о белой — ответ — указание» (sim-11).
//!
//! Движок камеры и рендер телефона живут в разных потоках, поэтому на каком кадре рендер увидит вопрос о белой и на
//! каком — указание из ответа, решает гонка. От этих кадров зависит, чьё показание источника прочитано, а значит и
//! цель белой (у мёртвой зоны есть память). Повтор на ПК разыгрывает записанные телефоном кадры.
//!
//! Порт расписания — как у ответов видеокарты ([`crate::answer_schedule`]): камера симулятора реализует его (только
//! она знает, какой метке записи отвечает метка часов прогона), рендер спрашивает. Все метки — метки сенсора на ЧАСАХ
//! ПРОГОНА.

use std::fmt::Debug;
use std::sync::Arc;

use serde::Serialize;

/// Обмен, записанный телефоном.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhiteExchangeTurn {
    /// Кадр, на котором рендер телефона ответил на заявку.
    pub answered_on_sensor_ns: i64,
    /// Кадр, на котором он впервые увидел указание из этого ответа.
    pub seen_on_sensor_ns: i64,
}

/// Расписание обменов одного прогона.
pub trait WhiteExchangeSchedule: Send + Sync + Debug {
    /// Рендер готовит кадр `frame_sensor_ns`: записан ли на нём ответ телефона на заявку. Зовётся на каждом
    /// подготавливаемом кадре — по этим вызовам расписание знает, докуда дошёл прогон.
    fn exchange_answered_on(&self, frame_sensor_ns: i64) -> Option<WhiteExchangeTurn>;

    /// Источник прогона ответил на заявку на кадре `frame_sensor_ns`.
    fn note_answered(&self, frame_sensor_ns: i64);

    /// Указание из ответа, данного на кадре `answered_on_sensor_ns`, стало видно рендеру на кадре `seen_on_sensor_ns`.
    fn note_seen(&self, answered_on_sensor_ns: i64, seen_on_sensor_ns: i64);

    /// Заявка движка ушла (отменена или заменена), так и не показанная рендеру: записанного кадра для неё не было.
    fn note_request_never_shown(&self);
}

/// Расписание, общее для камеры симулятора и рендера.
pub type SharedWhiteExchangeSchedule = Arc<dyn WhiteExchangeSchedule>;

/// Как прогон повторил обмены о белой (часть [`crate::answer_schedule::PhoneTempoReport`]).
///
/// `exchanges_on_schedule + answers_missing + directives_off_schedule + exchanges_never_reached` — все обмены,
/// записанные телефоном на отрезке.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct WhiteTempoReport {
    /// Ответ и указание — на тех же кадрах, что на телефоне.
    pub exchanges_on_schedule: u64,
    /// Отступление: кадр ответа телефона прошёл, а прогон на нём не ответил (заявки не было или источник не готов).
    pub answers_missing: u64,
    /// Отступление: ответ дан на кадре телефона, а указание из него пришло не на том кадре или не пришло вовсе.
    pub directives_off_schedule: u64,
    /// Обмен в хвосте материала: его кадров прогон не готовил.
    pub exchanges_never_reached: u64,
    /// Заявки движка, ушедшие не показанными: записанного кадра для них не нашлось. Норма — снятые рукой,
    /// блокировкой и концом материала.
    pub requests_never_shown: u64,
}
