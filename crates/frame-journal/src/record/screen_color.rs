//! Цвет экрана (`screen_color`, вход): в каком цветовом пространстве приложение считает картинку показа (sim-11).
//!
//! Это свойство железа и окна телефона, а не решение: порт на ПК не может узнать его из своей поверхности и берёт из
//! сцены. Владелец — поток рендера: запись идёт на первом обработанном кадре каждого файла журнала
//! (`cause = journal_file_start`, FR36) и на кадре, где цвет сменился.

use serde::{Deserialize, Serialize};

use super::InputCause;

/// Цветовое пространство экрана. Имена в журнале — те же, что у `processing_params.gamut`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenColorSpace {
    /// sRGB (BT.709, D65).
    Srgb,
    /// Display P3 (D65).
    DisplayP3,
}

impl ScreenColorSpace {
    /// Пространство по имени из журнала; `None` — имя этой сборке незнакомо.
    pub fn from_wire(name: &str) -> Option<Self> {
        [Self::Srgb, Self::DisplayP3]
            .into_iter()
            .find(|space| space.wire_name() == name)
    }

    /// Имя в журнале.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::DisplayP3 => "display_p3",
        }
    }
}

/// Запись `screen_color`, как её пишет рендер.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ScreenColorRecord {
    /// Кадр, с которого цвет действует.
    pub seq: u64,
    pub sensor_ns: i64,
    pub color_space: ScreenColorSpace,
    /// Повтор состояния в начале файла или смена.
    #[serde(skip_serializing_if = "InputCause::is_command")]
    pub cause: InputCause,
}

/// Та же запись, как её читает читатель входов: имя пространства — строкой, чтобы незнакомое (сцена новой сборки) не
/// делало строку нечитаемой, а называлось вызывающему.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScreenColorInput {
    pub seq: u64,
    pub sensor_ns: i64,
    pub color_space: String,
    #[serde(default)]
    pub cause: InputCause,
}
