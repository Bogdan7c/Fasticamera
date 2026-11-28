//! Настройки белого: правило возврата, скорость слежения, сторона кнопки.
//! Последняя белая и режим Auto сюда НЕ входят: это память камеры (`white.json`, решение 347).

use serde::{Deserialize, Serialize};

/// Что делать с белым, когда человек вернулся в приложение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteOnReturn {
    /// Взять белое у телефона заново — умолчание (WB37).
    #[default]
    TakeFromPhone,
    /// Оставить последнее своё.
    KeepLast,
}

/// Скорость слежения за белым телефона в режиме Auto: за сколько миллисекунд переходим к новому значению.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteFollowSpeed {
    /// 100 мс — резко.
    Ms100,
    /// 300 мс — умолчание (WB45).
    #[default]
    Ms300,
    /// 600 мс.
    Ms600,
    /// 1000 мс — плавно.
    Ms1000,
}

impl WhiteFollowSpeed {
    /// Все значения от быстрого к медленному.
    pub const ALL: [Self; 4] = [Self::Ms100, Self::Ms300, Self::Ms600, Self::Ms1000];

    /// Длительность перехода в миллисекундах.
    pub const fn transition_ms(self) -> u32 {
        match self {
            Self::Ms100 => 100,
            Self::Ms300 => 300,
            Self::Ms600 => 600,
            Self::Ms1000 => 1000,
        }
    }

    /// Ближайшее значение к произвольным миллисекундам (перенос из прежнего `white.json`).
    /// При равном расстоянии берётся более быстрое.
    pub fn nearest_to_ms(milliseconds: u32) -> Self {
        let mut best = Self::ALL[0];
        for candidate in Self::ALL {
            if candidate.transition_ms().abs_diff(milliseconds) < best.transition_ms().abs_diff(milliseconds) {
                best = candidate;
            }
        }
        best
    }
}

/// С какой стороны у большого пальца кнопка белого (WB35).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThumbSide {
    /// Справа — умолчание.
    #[default]
    Right,
    /// Слева.
    Left,
}

/// Группа «Белое».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WhiteSettings {
    /// Правило возврата.
    pub on_return: WhiteOnReturn,
    /// Скорость слежения.
    pub follow_speed: WhiteFollowSpeed,
    /// Сторона кнопки.
    pub button_side: ThumbSide,
}
