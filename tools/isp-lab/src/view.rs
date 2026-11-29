//! Как кадр ложится в окно: раскладка сравнения (одна сторона, шторка, бок о бок), масштаб и центр вида.
//!
//! Это чистая геометрия без GPU. По ней шейдер показа (`gpu::compose`) решает, какой пиксель кадра рисовать в
//! пикселе окна, а окно — какой пиксель кадра под курсором. Один источник правды: курсор и картинка не
//! разъедутся.
//!
//! # Правила
//! * Масштаб `s` — пикселей окна на пиксель кадра. «Вписать» — наибольший `s`, при котором кадр целиком в панели.
//! * Увеличение 100–800 % рисуется ближайшим пикселем, без сглаживания: виден каждый отсчёт (решение сессии 02).
//!   При `s < 1` (вписанный кадр больше панели) пиксель окна — среднее покрытых им пикселей кадра (`footprint`),
//!   иначе шум на уменьшенном кадре выглядел бы как мусор прореживания.
//! * Шторка: левее границы — левая сторона, правее и на границе — правая. Бок о бок: две панели по половине окна,
//!   в обеих один и тот же участок кадра.

/// Размер в пикселях.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelExtent {
    /// Ширина.
    pub width: u32,
    /// Высота.
    pub height: u32,
}

/// Какая сторона сравнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Левая («до» или набор A).
    Left,
    /// Правая («после» или набор B).
    Right,
}

/// Раскладка сравнения в окне.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ComparisonLayout {
    /// Одна сторона на всё окно.
    Single(Side),
    /// Шторка: граница — доля ширины окна 0…1 (левее — левая сторона).
    Shutter {
        /// Положение границы, доля ширины окна.
        split: f32,
    },
    /// Две панели рядом, один участок кадра.
    SideBySide,
}

/// Масштаб вида.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    /// Кадр целиком в панели.
    Fit,
    /// Проценты: 100 — пиксель кадра = пиксель окна. Диапазон — [`ZOOM_PERCENT_MIN`]…[`ZOOM_PERCENT_MAX`].
    Percent(u32),
}

/// Наименьшее увеличение, проценты.
pub const ZOOM_PERCENT_MIN: u32 = 100;
/// Наибольшее увеличение, проценты.
pub const ZOOM_PERCENT_MAX: u32 = 800;

impl Zoom {
    /// Увеличение в процентах, зажатое в разрешённый диапазон.
    pub fn percent(percent: u32) -> Self {
        Self::Percent(percent.clamp(ZOOM_PERCENT_MIN, ZOOM_PERCENT_MAX))
    }
}

/// Поворот показа по часовой стрелке (кадр серии — как его отдал сенсор; поворот — только вид, ISP он не касается).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    /// Как снято сенсором.
    #[default]
    None,
    /// 90° по часовой.
    Clockwise90,
    /// 180°.
    Half,
    /// 270° по часовой (90° против).
    Clockwise270,
}

impl Rotation {
    /// Поворот, при котором кадр выглядит как на экране телефона: ориентация сенсора из паспорта потока
    /// (`SENSOR_ORIENTATION` — на сколько по часовой повернуть кадр, чтобы он встал прямо при портретном телефоне).
    pub fn upright_for(sensor: camera_contract::geometry::SensorOrientation) -> Self {
        use camera_contract::geometry::SensorOrientation;
        match sensor {
            SensorOrientation::Degrees0 => Self::None,
            SensorOrientation::Degrees90 => Self::Clockwise90,
            SensorOrientation::Degrees180 => Self::Half,
            SensorOrientation::Degrees270 => Self::Clockwise270,
        }
    }

    /// Ещё 90° по часовой.
    pub fn turned_clockwise(self) -> Self {
        match self {
            Self::None => Self::Clockwise90,
            Self::Clockwise90 => Self::Half,
            Self::Half => Self::Clockwise270,
            Self::Clockwise270 => Self::None,
        }
    }

    /// Ещё 90° против часовой.
    pub fn turned_counterclockwise(self) -> Self {
        match self {
            Self::None => Self::Clockwise270,
            Self::Clockwise90 => Self::None,
            Self::Half => Self::Clockwise90,
            Self::Clockwise270 => Self::Half,
        }
    }

    /// Четверти оборота по часовой (0–3): так поворот уходит в шейдер показа.
    pub fn quarter_turns(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Clockwise90 => 1,
            Self::Half => 2,
            Self::Clockwise270 => 3,
        }
    }

    /// Размер кадра на экране: при четверти оборота стороны меняются местами.
    pub fn displayed(self, frame: PixelExtent) -> PixelExtent {
        match self {
            Self::None | Self::Half => frame,
            Self::Clockwise90 | Self::Clockwise270 => PixelExtent {
                width: frame.height,
                height: frame.width,
            },
        }
    }

    /// Смещение на экране (пиксели кадра, оси экрана) → смещение в кадре. Кадр, повёрнутый на 90° по часовой:
    /// шаг вправо по кадру виден шагом вниз, шаг вниз по кадру — шагом влево, то есть экран = (−y, x) кадра.
    pub fn screen_to_frame(self, [x, y]: [f64; 2]) -> [f64; 2] {
        match self {
            Self::None => [x, y],
            Self::Clockwise90 => [y, -x],
            Self::Half => [-x, -y],
            Self::Clockwise270 => [-y, x],
        }
    }
}

/// Вид: масштаб, точка кадра в центре панели и поворот показа.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewTransform {
    /// Масштаб.
    pub zoom: Zoom,
    /// Точка кадра (в пикселях кадра, без поворота) в центре панели. Для «вписать» не используется.
    pub center: [f64; 2],
    /// Поворот показа.
    pub rotation: Rotation,
}

impl ViewTransform {
    /// Вид «вписать» без поворота, центр — середина кадра.
    pub fn fit(frame: PixelExtent) -> Self {
        Self::fit_rotated(frame, Rotation::None)
    }

    /// Вид «вписать» с поворотом, центр — середина кадра.
    pub fn fit_rotated(frame: PixelExtent, rotation: Rotation) -> Self {
        Self {
            zoom: Zoom::Fit,
            center: [f64::from(frame.width) / 2.0, f64::from(frame.height) / 2.0],
            rotation,
        }
    }
}

/// Панель окна: прямоугольник, сторона и отображение «окно → кадр».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    /// Левый край панели в окне.
    pub left: u32,
    /// Ширина панели.
    pub width: u32,
    /// Высота панели (= высота окна).
    pub height: u32,
    /// Какая сторона (для шторки — сторона левее границы; правее решает [`Placement::side_at`]).
    pub side: Side,
    /// Пикселей окна на пиксель кадра.
    pub scale: f64,
    /// Точка кадра в центре панели.
    pub center: [f64; 2],
    /// Поворот показа.
    pub rotation: Rotation,
}

impl Panel {
    /// Точка кадра (вещественные пиксели кадра) для центра пикселя окна `(x, y)` этой панели.
    pub fn frame_point(&self, window_x: u32, window_y: u32) -> [f64; 2] {
        let panel_center_x = f64::from(self.left) + f64::from(self.width) / 2.0;
        let panel_center_y = f64::from(self.height) / 2.0;
        let screen_offset = [
            (f64::from(window_x) + 0.5 - panel_center_x) / self.scale,
            (f64::from(window_y) + 0.5 - panel_center_y) / self.scale,
        ];
        let [dx, dy] = self.rotation.screen_to_frame(screen_offset);
        [self.center[0] + dx, self.center[1] + dy]
    }
}

/// Раскладка кадра в окне целиком.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Панели слева направо (одна или две).
    pub panels: [Option<Panel>; 2],
    /// Граница шторки в пикселях окна (`None` — шторки нет).
    pub shutter_x: Option<u32>,
    /// Размер кадра.
    pub frame: PixelExtent,
}

/// Что под пикселем окна.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowHit {
    /// Сторона сравнения.
    pub side: Side,
    /// Пиксель кадра (целые координаты, внутри кадра).
    pub frame_pixel: [u32; 2],
}

impl Placement {
    /// Раскладывает кадр `frame` в окне `window` по раскладке и виду.
    pub fn new(window: PixelExtent, frame: PixelExtent, layout: ComparisonLayout, view: ViewTransform) -> Self {
        let displayed = view.rotation.displayed(frame);
        let panel_for = |left: u32, width: u32, side: Side| {
            let fit_scale = (f64::from(width) / f64::from(displayed.width))
                .min(f64::from(window.height) / f64::from(displayed.height));
            let (scale, center) = match view.zoom {
                Zoom::Fit => (fit_scale, ViewTransform::fit(frame).center),
                Zoom::Percent(percent) => (f64::from(percent) / 100.0, view.center),
            };
            Panel {
                left,
                width,
                height: window.height,
                side,
                scale,
                center,
                rotation: view.rotation,
            }
        };
        match layout {
            ComparisonLayout::Single(side) => Self {
                panels: [Some(panel_for(0, window.width, side)), None],
                shutter_x: None,
                frame,
            },
            ComparisonLayout::Shutter { split } => {
                let split = f64::from(split.clamp(0.0, 1.0));
                // Ширина окна ≤ u32: произведение доли 0…1 на неё помещается в u32.
                let shutter_x = (split * f64::from(window.width)).round() as u32;
                Self {
                    panels: [Some(panel_for(0, window.width, Side::Left)), None],
                    shutter_x: Some(shutter_x),
                    frame,
                }
            }
            ComparisonLayout::SideBySide => {
                let half = window.width / 2;
                Self {
                    panels: [
                        Some(panel_for(0, half, Side::Left)),
                        Some(panel_for(half, window.width - half, Side::Right)),
                    ],
                    shutter_x: None,
                    frame,
                }
            }
        }
    }

    /// Сторона, которую рисует пиксель окна `x` панели `panel` (шторка делит одну панель).
    pub fn side_at(&self, panel: &Panel, window_x: u32) -> Side {
        match self.shutter_x {
            Some(shutter_x) if window_x >= shutter_x => Side::Right,
            Some(_) => Side::Left,
            None => panel.side,
        }
    }

    /// Панель, в которую попадает пиксель окна `x`.
    pub fn panel_at(&self, window_x: u32) -> Option<&Panel> {
        self.panels
            .iter()
            .flatten()
            .find(|panel| window_x >= panel.left && window_x < panel.left + panel.width)
    }

    /// Что под пикселем окна: сторона и пиксель кадра; `None` — пиксель вне кадра (поле вокруг).
    pub fn hit(&self, window_x: u32, window_y: u32) -> Option<WindowHit> {
        let panel = self.panel_at(window_x)?;
        if window_y >= panel.height {
            return None;
        }
        let [x, y] = panel.frame_point(window_x, window_y);
        if x < 0.0 || y < 0.0 || x >= f64::from(self.frame.width) || y >= f64::from(self.frame.height) {
            return None;
        }
        Some(WindowHit {
            side: self.side_at(panel, window_x),
            // Проверено выше: 0 ≤ x < ширины кадра, поэтому floor помещается в u32.
            frame_pixel: [x.floor() as u32, y.floor() as u32],
        })
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
