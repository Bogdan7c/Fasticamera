//! Поворот показа кадра («окно в мир») глазами экрана: как точка на экране соотносится с точкой в кадре.
//!
//! В `VIDEO + Horizon` превью контр-вращает кадр файла вокруг центра прямоугольника видоискателя и чуть увеличивает его,
//! чтобы в углах не было пустоты. Рендер сообщает экрану, что РЕАЛЬНО ушло в компоновщик (угол и увеличение). Этого
//! достаточно, чтобы тап по картинке попал в ту точку кадра, которую человек видит под пальцем, а квадрат фокуса —
//! в то место экрана, где эта точка кадра нарисована сейчас.
//!
//! # Соглашения (те же, что у компоновщика, `gpu_vulkan::display_roll`)
//! * Угол — по часовой стрелке для зрителя экрана (ось `y` смотрит вниз), радианы; уже учитывает зеркало показа, поэтому
//!   второго зеркала здесь нет.
//! * Смещения — от центра прямоугольника видоискателя, в одних и тех же единицах по обеим осям (pt): поворот в
//!   неквадратном прямоугольнике делается в пикселях, а не в долях.
//! * Компоновщик для пикселя экрана со смещением `d` берёт точку кадра `d' = (c·dx + s·dy, −s·dx + c·dy)`,
//!   где `(c, s) = (cos θ / zoom, sin θ / zoom)`. Это [`DisplayRoll::frame_offset_of_screen`]; обратное —
//!   [`DisplayRoll::screen_offset_of_frame`].
//! * Пример знака: при `θ > 0` тап правее центра попадает в точку кадра правее центра и ВЫШЕ его.

/// Поворот и увеличение, с которыми кадр показан на экране.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayRoll {
    /// Угол по часовой стрелке для зрителя экрана, радианы.
    clockwise_rad: f32,
    /// Вписывающее увеличение (`>= 1`), с которым картинка заполняет прямоугольник без пустых углов.
    zoom: f32,
}

impl DisplayRoll {
    /// Без поворота: кадр показан как есть. Преобразования возвращают вход без единой арифметической операции.
    pub const NONE: Self = Self {
        clockwise_rad: 0.0,
        zoom: 1.0,
    };

    /// Поворот из фактов рендера. Не число, бесконечность и увеличение меньше единицы — это негодные факты: возвращается
    /// [`Self::NONE`] (честнее показать тап «как без поворота», чем повернуть его на мусорный угол).
    pub fn from_applied(clockwise_rad: f32, zoom: f32) -> Self {
        let usable = clockwise_rad.is_finite() && zoom.is_finite() && zoom >= 1.0;
        if usable && clockwise_rad != 0.0 {
            Self { clockwise_rad, zoom }
        } else {
            Self::NONE
        }
    }

    /// Поворота нет (угол ровно ноль или факты негодны).
    pub fn is_none(self) -> bool {
        self.clockwise_rad == 0.0
    }

    /// Смещение в кадре, которое видит пользователь под точкой экрана со смещением `screen_offset` от центра.
    /// Это формула компоновщика (см. модуль).
    pub fn frame_offset_of_screen(self, screen_offset: (f64, f64)) -> (f64, f64) {
        if self.is_none() {
            return screen_offset;
        }
        let (cos_over_zoom, sin_over_zoom) = self.basis();
        let (dx, dy) = screen_offset;
        (
            cos_over_zoom * dx + sin_over_zoom * dy,
            -sin_over_zoom * dx + cos_over_zoom * dy,
        )
    }

    /// Обратное к [`Self::frame_offset_of_screen`]: где на экране нарисована точка кадра со смещением `frame_offset`.
    /// Матрица прямого преобразования — поворот, делённый на `zoom`, поэтому обратная — транспонированный поворот,
    /// умноженный на `zoom`.
    pub fn screen_offset_of_frame(self, frame_offset: (f64, f64)) -> (f64, f64) {
        if self.is_none() {
            return frame_offset;
        }
        let (cos_over_zoom, sin_over_zoom) = self.basis();
        let zoom_squared = f64::from(self.zoom) * f64::from(self.zoom);
        let (fx, fy) = frame_offset;
        (
            zoom_squared * (cos_over_zoom * fx - sin_over_zoom * fy),
            zoom_squared * (sin_over_zoom * fx + cos_over_zoom * fy),
        )
    }

    /// Базис `(cos θ / zoom, sin θ / zoom)` в `f64`.
    fn basis(self) -> (f64, f64) {
        let angle = f64::from(self.clockwise_rad);
        let zoom = f64::from(self.zoom);
        (angle.cos() / zoom, angle.sin() / zoom)
    }
}

#[cfg(test)]
#[path = "display_roll_tests.rs"]
mod tests;
