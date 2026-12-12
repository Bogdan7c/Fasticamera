//! Открытые по составу значения полей записей: причины и маршруты, набор которых задаёт продюсер.

use serde::Serialize;

/// Короткая метка из открытого набора значений (например, причина отказа взвода).
///
/// Это `&'static str`: запись не выделяет память и остаётся `Copy` (инвариант 1 сессии: ни аллокации на
/// потоке отрисовки). Значения — константы продюсера в `snake_case`; журнал их не знает и не проверяет
/// (бриф: «продюсер маппит свои типы причин у себя»). Закрытые по составу значения журнала — отдельные
/// перечисления (`FrameLostReason`, `ThermalLevel`, ...), а не метки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct StaticLabel(&'static str);

impl StaticLabel {
    /// Метка из строковой константы продюсера.
    pub const fn new(text: &'static str) -> Self {
        Self(text)
    }

    /// Текст метки.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}
