//! [`DisplayRoll`] — поворот ПОКАЗАННОЙ картинки вокруг центра прямоугольника назначения («окно в мир»).
//!
//! Превью стабилизированного видео контр-вращает кадр файла, чтобы горизонт на экране оставался параллелен
//! настоящему. Поворот делается внутри существующего компоновщика ([`crate::compositor::ImageCompositor`]):
//! без лишнего прохода и без пересборки картинки. Кодер и файл поворот не видят — окно кодера собирается без него.
//!
//! # Соглашение о знаке (единственное место, где оно записано)
//! * Угол — ЭКРАННЫЙ, по часовой стрелке для зрителя экрана (ось `y` экрана смотрит вниз): при `θ > 0` точка
//!   картинки справа от центра уезжает ВНИЗ, точка сверху — вправо.
//! * Поворот применяется в логических (экранных) координатах ДО `source_flags` окна (поворот и зеркало
//!   источника), поэтому зеркало источника на экранный угол не влияет. Пересчёт «угол в осях буфера камеры →
//!   экранный угол» (смена знака при зеркальном показе) делает вызывающий в ОДНОМ месте — владелец показа
//!   видеоцепочки (`render-loop`, `display_roll::screen_roll_for`).
//!
//! # Как это считает шейдер
//! Для пикселя назначения со смещением `d = (dx, dy)` от центра прямоугольника (в пикселях назначения)
//! образ в источнике берётся из `d' = (c·dx + s·dy, −s·dx + c·dy)` (обратный поворот на `−θ`), где
//! `(c, s) = (cos θ / zoom, sin θ / zoom)` — [`DisplayRoll::inverse_basis`]. Деление на `zoom` — вписывающее
//! увеличение: оно не даёт повёрнутой картинке оставить на углах прямоугольника то, чего в ней нет.
//! Поворот в ПИКСЕЛЯХ назначения, а не в нормированных долях: на неквадратном прямоугольнике доли дали бы
//! перекос.
//!
//! # Вписывающее увеличение
//! Для прямоугольника `W×H`, целиком покрытого повёрнутой на `θ` картинкой того же размера:
//! `zoom = |cos θ| + max(W/H, H/W) · |sin θ|` ([`DisplayRoll::inscribed_zoom_for`], `|θ| ≤ 90°`). Это ТОЧНАЯ
//! граница покрытия: угол прямоугольника попадает ровно на край содержимого, а зажим выборки в
//! `[0.5, content − 0.5]` дал бы там размазанный край. Поэтому реальное увеличение
//! ([`DisplayRoll::zoom_for`]) покрывает прямоугольник, расширенный на [`COVERAGE_GUARD_PX`] пикселей
//! назначения во все стороны; запас нарастает от нуля на первых [`GUARD_RAMP_RAD`], чтобы увеличение
//! оставалось непрерывным при `θ → 0` (угол ровно `0` — «без поворота», `zoom = 1`). Запас в один пиксель
//! назначения равен как минимум половине текселя источника, пока источник не мельче назначения (видеоцепочка
//! 1080p/4K на экране телефона). Ни угол, ни увеличение не сглаживаются: стабилизатор уже отдаёт гладкий угол.

use crate::error::GpuError;

/// Наибольший по модулю угол, который принимает [`DisplayRoll::new`]: формула вписывания верна до четверти оборота.
pub const MAX_ABS_ROLL_RAD: f32 = std::f32::consts::FRAC_PI_2;

/// Запас покрытия вокруг прямоугольника назначения, пиксели назначения (см. модуль).
pub const COVERAGE_GUARD_PX: f32 = 1.0;

/// Угол, на котором запас покрытия набирает полное значение (`2°`); ниже — нарастает линейно от нуля.
pub const GUARD_RAMP_RAD: f32 = 2.0 * std::f32::consts::PI / 180.0;

/// Поворот показа на `clockwise_rad` по часовой стрелке (экранный угол, см. модуль).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayRoll {
    clockwise_rad: f32,
}

impl DisplayRoll {
    /// Поворот на `clockwise_rad` радиан по часовой стрелке. Не число, бесконечность и угол по модулю больше
    /// [`MAX_ABS_ROLL_RAD`] — `InvalidArgument` (вызывающий считает отказ и показывает без поворота).
    pub fn new(clockwise_rad: f32) -> Result<Self, GpuError> {
        if !clockwise_rad.is_finite() || clockwise_rad.abs() > MAX_ABS_ROLL_RAD {
            return Err(GpuError::InvalidArgument {
                what: format!(
                    "угол поворота показа {clockwise_rad} рад: нужно конечное число не больше {MAX_ABS_ROLL_RAD} по модулю"
                ),
            });
        }
        Ok(Self { clockwise_rad })
    }

    /// Угол по часовой стрелке для зрителя экрана, радианы.
    pub fn clockwise_rad(self) -> f32 {
        self.clockwise_rad
    }

    /// Угол ровно ноль: поворота нет, шейдер ветку поворота пропускает.
    pub fn is_identity(self) -> bool {
        self.clockwise_rad == 0.0
    }

    /// Вписывающее увеличение БЕЗ запаса: `|cos θ| + max(W/H, H/W) · |sin θ|` (см. модуль). Нулевая сторона —
    /// `1.0` (прямоугольника нет, а компоновщик такой запрос и так отвергает).
    pub fn inscribed_zoom_for(self, width: u32, height: u32) -> f32 {
        if width == 0 || height == 0 {
            return 1.0;
        }
        let (width, height) = (width as f32, height as f32);
        let (cos, sin) = (self.clockwise_rad.cos().abs(), self.clockwise_rad.sin().abs());
        cos + (width / height).max(height / width) * sin
    }

    /// Увеличение, которое реально применяет показ: покрывает прямоугольник `width×height`, расширенный на
    /// [`COVERAGE_GUARD_PX`] (с нарастанием запаса на первых [`GUARD_RAMP_RAD`]). Для нулевого угла — ровно `1.0`.
    pub fn zoom_for(self, width: u32, height: u32) -> f32 {
        if self.is_identity() || width == 0 || height == 0 {
            return 1.0;
        }
        let (width, height) = (width as f32, height as f32);
        let (cos, sin) = (self.clockwise_rad.cos().abs(), self.clockwise_rad.sin().abs());
        let guard = COVERAGE_GUARD_PX * (self.clockwise_rad.abs() / GUARD_RAMP_RAD).min(1.0);
        // Обратный поворот: пиксель назначения на расстоянии `(W/2 + g, H/2 + g)` от центра не должен выходить за
        // половину ширины/высоты картинки — отдельно по каждой оси результата.
        let zoom_x = (cos * (width / 2.0 + guard) + sin * (height / 2.0 + guard)) / (width / 2.0);
        let zoom_y = (sin * (width / 2.0 + guard) + cos * (height / 2.0 + guard)) / (height / 2.0);
        zoom_x.max(zoom_y)
    }

    /// Базис обратного поворота для push-констант: `(cos θ / zoom, sin θ / zoom)`. Для нулевого угла — `[0, 0]`:
    /// нули означают «без поворота» (раскладка push-констант не меняется, шейдер пропускает ветку).
    pub fn inverse_basis(self, width: u32, height: u32) -> [f32; 2] {
        if self.is_identity() {
            return [0.0, 0.0];
        }
        let zoom = self.zoom_for(width, height);
        [self.clockwise_rad.cos() / zoom, self.clockwise_rad.sin() / zoom]
    }

    /// CPU-эталон шейдера: куда в картинке (доли `[0, 1]` прямоугольника) смотрит пиксель назначения с долей
    /// `relative`, если прямоугольник назначения — `destination_size` пикселей. Нулевой угол возвращает `relative`
    /// без изменений.
    pub fn source_relative(self, relative: [f32; 2], destination_size: [u32; 2]) -> [f32; 2] {
        if self.is_identity() {
            return relative;
        }
        let size = [destination_size[0] as f32, destination_size[1] as f32];
        let [cos_over_zoom, sin_over_zoom] = self.inverse_basis(destination_size[0], destination_size[1]);
        // Смещение от центра прямоугольника в пикселях назначения.
        let offset = [(relative[0] - 0.5) * size[0], (relative[1] - 0.5) * size[1]];
        let rolled = [
            cos_over_zoom * offset[0] + sin_over_zoom * offset[1],
            -sin_over_zoom * offset[0] + cos_over_zoom * offset[1],
        ];
        [rolled[0] / size[0] + 0.5, rolled[1] / size[1] + 0.5]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECTANGLES: [(&str, u32, u32); 3] = [("16:9", 1280, 720), ("9:16", 720, 1280), ("квадрат", 800, 800)];

    fn roll(degrees: f32) -> DisplayRoll {
        DisplayRoll::new(degrees.to_radians()).expect("угол в пределах")
    }

    #[test]
    fn zero_angle_is_the_identity_with_unit_zoom_and_zero_basis() {
        let identity = DisplayRoll::new(0.0).unwrap();
        assert!(identity.is_identity());
        for (_, width, height) in RECTANGLES {
            assert_eq!(identity.zoom_for(width, height), 1.0);
            assert_eq!(identity.inscribed_zoom_for(width, height), 1.0);
            assert_eq!(
                identity.inverse_basis(width, height),
                [0.0, 0.0],
                "ноль = «без поворота»"
            );
        }
        let relative = [0.31, 0.77];
        assert_eq!(identity.source_relative(relative, [640, 360]), relative);
        assert!(!roll(0.1).is_identity());
    }

    #[test]
    fn inscribed_zoom_follows_the_documented_formula_for_wide_tall_and_square_rectangles() {
        for degrees in [0.0_f32, 5.0, 30.0] {
            let (sin, cos) = degrees.to_radians().sin_cos();
            for (name, width, height) in RECTANGLES {
                let longer_over_shorter = (width.max(height) as f32) / (width.min(height) as f32);
                let wanted = cos + longer_over_shorter * sin;
                let actual = roll(degrees).inscribed_zoom_for(width, height);
                assert!(
                    (actual - wanted).abs() < 1e-5,
                    "{name} {degrees}°: {actual} против {wanted}"
                );
            }
        }
        // Конкретные числа: 16:9 на 30° = cos30 + 16/9·sin30 = 0.8660 + 0.8889 = 1.7549; квадрат на 30° = 1.3660.
        assert!((roll(30.0).inscribed_zoom_for(1280, 720) - 1.7549).abs() < 1e-3);
        assert!((roll(30.0).inscribed_zoom_for(800, 800) - 1.3660).abs() < 1e-3);
        // Знак угла на увеличение не влияет, но влияет на сторону поворота.
        assert_eq!(
            roll(-30.0).inscribed_zoom_for(1280, 720),
            roll(30.0).inscribed_zoom_for(1280, 720)
        );
    }

    #[test]
    fn real_zoom_adds_only_a_small_guard_and_is_continuous_towards_zero() {
        for (name, width, height) in RECTANGLES {
            for degrees in [5.0_f32, 30.0] {
                let exact = roll(degrees).inscribed_zoom_for(width, height);
                let real = roll(degrees).zoom_for(width, height);
                assert!(
                    real > exact,
                    "{name} {degrees}°: запас покрытия обязан увеличить масштаб"
                );
                assert!(
                    real < exact + 0.01,
                    "{name} {degrees}°: запас мал ({real} против {exact})"
                );
            }
            // Непрерывность: рядом с нулём масштаб почти единица, а не скачок на запас.
            let tiny = roll(0.001).zoom_for(width, height);
            assert!((tiny - 1.0).abs() < 1e-3, "{name}: {tiny}");
        }
    }

    #[test]
    fn constructor_rejects_non_finite_and_too_large_angles() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.58, -1.58, 3.0, -7.0] {
            assert!(DisplayRoll::new(bad).is_err(), "{bad}");
        }
        for good in [0.0, -0.0, 0.5, -0.5, MAX_ABS_ROLL_RAD, -MAX_ABS_ROLL_RAD] {
            assert!(DisplayRoll::new(good).is_ok(), "{good}");
        }
    }

    /// Положительный угол поворачивает картинку по часовой: справа от центра показан образ, который в картинке
    /// был ВЫШЕ центра (верх переехал вправо), а под центром — образ, который был ПРАВЕЕ центра (правая часть
    /// уехала вниз). Знак проверяется по геометрии движения, а не по формуле.
    #[test]
    fn positive_angle_rotates_the_picture_clockwise_on_screen() {
        let size = [200_u32, 200];
        let clockwise = roll(20.0);
        // Пиксель справа от центра (доля 0.75, 0.5) показывает то, что в картинке было ВЫШЕ центра (y < 0.5):
        // значит, верх картинки переехал вправо — поворот по часовой.
        let right = clockwise.source_relative([0.75, 0.5], size);
        assert!(right[1] < 0.5, "справа от центра виден верх картинки: {right:?}");
        assert!(right[0] > 0.5);
        // Пиксель под центром (0.5, 0.75) показывает то, что было ПРАВЕЕ центра: правая часть уехала вниз.
        let below = clockwise.source_relative([0.5, 0.75], size);
        assert!(below[0] > 0.5, "под центром виден правый край картинки: {below:?}");
        // Обратный знак — зеркальная картина.
        let counter = roll(-20.0).source_relative([0.75, 0.5], size);
        assert!(counter[1] > 0.5, "{counter:?}");
    }

    #[test]
    fn rectangle_corners_map_strictly_inside_the_content_so_no_clamp_and_no_background_is_needed() {
        // Содержимое вдвое больше назначения (так, как видеоцепочка 1080p/4K показывается на экране телефона).
        for (name, width, height) in RECTANGLES {
            let content = [(width * 2) as f32, (height * 2) as f32];
            for degrees in [5.0_f32, 30.0, -30.0, 60.0] {
                let applied = roll(degrees);
                for corner in [[0.0_f32, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
                    let relative = applied.source_relative(corner, [width, height]);
                    // Окно без зума и зеркала: текселя = доля · размер содержимого (без зажима).
                    let texel = [relative[0] * content[0], relative[1] * content[1]];
                    assert!(
                        texel[0] > 0.5 && texel[0] < content[0] - 0.5 && texel[1] > 0.5 && texel[1] < content[1] - 0.5,
                        "{name} {degrees}°: угол {corner:?} → {texel:?} вне ({content:?} − 0.5)"
                    );
                }
            }
        }
    }

    #[test]
    fn the_exact_formula_alone_would_land_a_corner_on_the_content_edge() {
        // Обоснование запаса: без него угол прямоугольника попадает ровно на край содержимого (зажим размазал бы край).
        // Для 16:9 на 30° определяющая ось — вертикальная (`W/H` больше единицы).
        let (width, height) = (1280_u32, 720_u32);
        let degrees = 30.0_f32;
        let exact_zoom = roll(degrees).inscribed_zoom_for(width, height);
        let (sin, cos) = degrees.to_radians().sin_cos();
        // Правый верхний угол: смещение (W/2, −H/2) → обратный поворот → вертикальная доля ровно −1.0 (край).
        let (offset_x, offset_y) = (width as f32 / 2.0, -(height as f32) / 2.0);
        let rolled_y = (-sin * offset_x + cos * offset_y) / exact_zoom;
        assert!((rolled_y / (height as f32 / 2.0) + 1.0).abs() < 1e-4, "{rolled_y}");
        // А реальное увеличение (с запасом) уводит тот же угол строго внутрь.
        let real_rolled_y = (-sin * offset_x + cos * offset_y) / roll(degrees).zoom_for(width, height);
        assert!(real_rolled_y.abs() < height as f32 / 2.0 - 0.5, "{real_rolled_y}");
    }

    #[test]
    fn corner_images_of_a_wide_rectangle_stay_inside_for_both_signs() {
        // Знак угла не меняет покрытие: обе стороны поворота дают углы строго внутри.
        for degrees in [30.0_f32, -30.0] {
            let applied = roll(degrees);
            for corner in [[0.0_f32, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
                let relative = applied.source_relative(corner, [1280, 720]);
                assert!(
                    relative.iter().all(|value| *value > 0.0 && *value < 1.0),
                    "{degrees}°: {corner:?} → {relative:?}"
                );
            }
        }
    }
}
