//! Облик синтетической сцены для проверок камеры симулятора: калибровка цвета в паспортах, узнаваемая картинка и
//! гироскоп с известным поворотом.
//!
//! По умолчанию всё прежнее (без калибровки, градиент с квадратом, качания «рукой»): эталонные сцены в репозитории
//! не меняются ни на байт. Остальные варианты нужны проверкам «приложение целиком на сцене», где картинку смотрят
//! на экране и в снимке, а поворот телефона сверяют с поправкой стабилизатора.

use camera_contract::capabilities::{ColorCalibrationSet, Matrix3x3, Rational, ReferenceIlluminant};
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence};
use camera_contract::geometry::PixelSize;

use super::FIRST_FRAME_NANOS;
use super::content::{SyntheticFrameLayout, WHITE_LEVEL, gyro_at, pack_raw10, triple};
use crate::scene::SensorSample;

/// Есть ли в паспортах калибровка цвета. Без неё настоящий рендер кадр не показывает (видоискатель чёрный).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyntheticCalibration {
    /// Матриц нет.
    #[default]
    Absent,
    /// Одна калибровка дневного света: матрицы основной камеры телефона.
    Daylight,
}

/// Цвет поля кадра в значениях RAW10: красные, зелёные и синие ячейки мозаики.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticColor {
    pub red: u32,
    pub green: u32,
    pub blue: u32,
}

impl SyntheticColor {
    /// После усилений баланса белого синтетики (R ×1,93, B ×1,61) на экране видно, что преобладает.
    pub const RED: Self = Self::new(520, 150, 100);
    pub const GREEN: Self = Self::new(110, 620, 110);
    pub const BLUE: Self = Self::new(90, 170, 560);

    pub const fn new(red: u32, green: u32, blue: u32) -> Self {
        Self { red, green, blue }
    }

    /// Цвет камеры синтетической сцены: «2» — красная, «3» — зелёная, «1» — синяя.
    pub fn of_camera(camera: &str) -> Self {
        match camera {
            "3" => Self::GREEN,
            "1" => Self::BLUE,
            _ => Self::RED,
        }
    }
}

/// Откуда берётся цвет поля у картинки с номером.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticTint {
    /// По камере кадра ([`SyntheticColor::of_camera`]).
    ByCamera,
    /// Один на всю сцену: так подложенная сцена отличается от основной.
    Fixed(SyntheticColor),
}

/// Что нарисовано на кадрах.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyntheticPicture {
    /// Градиент и бегущий квадрат ([`SyntheticFrameLayout::frame_bytes`]).
    #[default]
    Gradient,
    /// Ровное цветное поле и полоса из [`NumberStrip::BITS`] клеток с номером кадра: белая клетка — единица,
    /// чёрная — ноль, старший бит первым по ширине кадра.
    Numbered(SyntheticTint),
}

/// Где на кадре лежит полоса с номером, долями ширины и высоты. Держится в середине кадра: кроп стабилизации и
/// цифровой зум краёв её не срезают.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NumberStrip;

impl NumberStrip {
    pub const BITS: u32 = 8;
    /// Левый край первой клетки и ширина клетки.
    pub const LEFT: f32 = 0.22;
    pub const CELL_WIDTH: f32 = 0.07;
    /// Верх и низ полосы.
    pub const TOP: f32 = 0.42;
    pub const BOTTOM: f32 = 0.58;

    /// Значения клеток в RAW10: белая — нейтральная после баланса белого, чёрная — около чёрного уровня.
    pub(super) const LIT: SyntheticColor = SyntheticColor::new(490, 900, 580);
    pub(super) const DARK: SyntheticColor = SyntheticColor::new(64, 64, 64);

    /// Середина клетки `bit` (0 — старший бит) долями кадра `(по ширине, по высоте)`.
    pub fn cell_center(bit: u32) -> (f32, f32) {
        (
            Self::LEFT + Self::CELL_WIDTH * (bit as f32 + 0.5),
            (Self::TOP + Self::BOTTOM) / 2.0,
        )
    }
}

/// Ось телефона (система отсчётов датчика: x — вправо по экрану, y — вверх, z — из экрана).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticAxis {
    X,
    Y,
    Z,
}

/// Как телефон двигался.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SyntheticMotion {
    /// Медленные качания рукой вокруг трёх осей.
    #[default]
    HandSway,
    /// Известная тряска вокруг одной оси: угол — треугольная волна с нулевым средним, угол в начале сцены — ноль и
    /// растёт. Скорость, которую пишет гироскоп, — меандр `±4·амплитуда·частота`.
    TriangleShake {
        axis: SyntheticAxis,
        amplitude_rad: f32,
        frequency_hz: f32,
    },
}

impl SyntheticMotion {
    /// Угол тряски через `seconds` после начала волны, рад. Для качаний рукой известного угла нет (`None`).
    pub fn shake_angle_rad(self, seconds: f64) -> Option<f64> {
        let Self::TriangleShake {
            amplitude_rad,
            frequency_hz,
            ..
        } = self
        else {
            return None;
        };
        // Фаза 0 — ноль угла на подъёме: треугольник начинается с четверти своего периода.
        let phase = (seconds * f64::from(frequency_hz) + 0.25).rem_euclid(1.0);
        Some(f64::from(amplitude_rad) * (1.0 - 4.0 * (phase - 0.5).abs()))
    }

    /// Скорость тряски по трём осям телефона, рад/с; `None` — качания рукой.
    pub(super) fn shake_rate(self, seconds: f64) -> Option<[f32; 3]> {
        let Self::TriangleShake {
            axis,
            amplitude_rad,
            frequency_hz,
        } = self
        else {
            return None;
        };
        let phase = (seconds * f64::from(frequency_hz) + 0.25).rem_euclid(1.0);
        let speed = 4.0 * amplitude_rad * frequency_hz * if phase < 0.5 { 1.0 } else { -1.0 };
        let mut rate = [0.0; 3];
        rate[axis as usize] = speed;
        Some(rate)
    }
}

/// Какую матрицу называет паспорт потока. Кадр сцены мал, а профиль движения телефона задан в пикселях настоящей
/// матрицы: чтобы стабилизатор получил по нему годную геометрию, паспорт объявляет кадр её уменьшенной копией.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyntheticMatrix {
    /// Матрица размером с кадр (прежнее поведение).
    #[default]
    OfBuffer,
    /// Матрица размера `_0`, кадр — вся она с биннингом.
    Binned(PixelSize),
}

/// Как от кадра к кадру меняется ответ камеры о белой (только со `SyntheticCalibration::Daylight`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyntheticWhite {
    /// Коэффициенты чуть дышат: значение «живое», но свет один (мёртвая зона слежения его не видит).
    #[default]
    Breathing,
    /// Свет заметно меняется от кадра к кадру: по значению, взятому приложением, видно, с какого кадра оно взято.
    Walking,
}

/// Всё, чем сцена проверки отличается от эталонной.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SyntheticAppearance {
    pub matrix: SyntheticMatrix,
    pub calibration: SyntheticCalibration,
    pub picture: SyntheticPicture,
    pub motion: SyntheticMotion,
    pub white: SyntheticWhite,
}

impl SyntheticAppearance {
    /// Узнаваемая сцена: калибровка цвета и картинка с номером кадра по камерам.
    pub const RECOGNIZABLE: Self = Self {
        matrix: SyntheticMatrix::OfBuffer,
        calibration: SyntheticCalibration::Daylight,
        picture: SyntheticPicture::Numbered(SyntheticTint::ByCamera),
        motion: SyntheticMotion::HandSway,
        white: SyntheticWhite::Breathing,
    };

    /// Размер матрицы для паспорта потока с кадрами `layout`.
    pub(super) fn active_array(&self, layout: SyntheticFrameLayout) -> PixelSize {
        match self.matrix {
            SyntheticMatrix::OfBuffer => PixelSize::new(layout.width, layout.height),
            SyntheticMatrix::Binned(size) => size,
        }
    }

    /// Байты кадра камеры `camera` с номером `sequence` — то, что сцена с этим обликом кладёт на диск.
    pub fn frame_bytes(
        &self,
        layout: SyntheticFrameLayout,
        stream: crate::scene::segment::SceneStream,
        camera: &str,
        sequence: FrameSequence,
    ) -> Vec<u8> {
        match self.picture {
            SyntheticPicture::Gradient => layout.frame_bytes(stream, sequence),
            SyntheticPicture::Numbered(tint) => {
                let field = match tint {
                    SyntheticTint::ByCamera => SyntheticColor::of_camera(camera),
                    SyntheticTint::Fixed(color) => color,
                };
                numbered_frame(layout, field, sequence)
            }
        }
    }

    /// Ответ камеры о белой. С калибровкой цвета коэффициенты чуть дышат от кадра к кадру, как у автоматики телефона:
    /// побитово одинаковые значения приложение считает белой прошлого сеанса и у «телефона» белую не берёт.
    pub(super) fn breathe_white(&self, capture: &mut FrameCaptureMeta, sequence: FrameSequence) {
        if self.calibration != SyntheticCalibration::Daylight {
            return;
        }
        if let FrameCaptureMeta::Paired(details) = capture
            && let Some(gains) = &mut details.color.color_gains
        {
            let (step, period) = match self.white {
                SyntheticWhite::Breathing => (WHITE_BREATH_STEP, WHITE_BREATH_PERIOD),
                SyntheticWhite::Walking => (WHITE_WALK_STEP, WHITE_WALK_PERIOD),
            };
            gains.0[0] *= 1.0 + step * (sequence.0 % period) as f32;
        }
    }

    /// Калибровка цвета паспортов сцены с этим обликом: проверке она нужна, чтобы самой посчитать белую кадра.
    pub fn color_calibration(&self) -> Vec<ColorCalibrationSet> {
        match self.calibration {
            SyntheticCalibration::Absent => Vec::new(),
            SyntheticCalibration::Daylight => vec![ColorCalibrationSet {
                illuminant: ReferenceIlluminant::D65,
                color_matrix: matrix([9848, -3684, -1011, -2682, 11295, 1152, 588, 403, 5348], 10_000),
                forward_matrix: matrix([56, 49, 18, 28, 92, 8, 2, 12, 91], 128),
                calibration_transform: matrix([129, 0, 0, 0, 128, 0, 0, 0, 129], 128),
            }],
        }
    }
}

/// Дыхание коэффициента красного: шаг и число разных значений по кругу (вместе — 0,15 %, глазу не видно).
const WHITE_BREATH_STEP: f32 = 0.0005;
const WHITE_BREATH_PERIOD: u64 = 4;
/// То же у меняющегося света: соседние кадры расходятся намного дальше мёртвой зоны слежения.
const WHITE_WALK_STEP: f32 = 0.04;
const WHITE_WALK_PERIOD: u64 = 11;

fn matrix(numerators: [i32; 9], denominator: i32) -> Matrix3x3 {
    Matrix3x3(numerators.map(|numerator| Rational { numerator, denominator }))
}

/// Мозаика RGGB: поле цвета `field` и полоса с номером кадра.
fn numbered_frame(layout: SyntheticFrameLayout, field: SyntheticColor, sequence: FrameSequence) -> Vec<u8> {
    let (width, height) = (layout.width as f32, layout.height as f32);
    let color_at = |column: u32, row: u32| {
        let (across, down) = (column as f32 / width, row as f32 / height);
        if !(NumberStrip::TOP..NumberStrip::BOTTOM).contains(&down) {
            return field;
        }
        let cell = ((across - NumberStrip::LEFT) / NumberStrip::CELL_WIDTH).floor();
        if !(0.0..NumberStrip::BITS as f32).contains(&cell) {
            return field;
        }
        let bit = NumberStrip::BITS - 1 - cell as u32;
        if (sequence.0 >> bit) & 1 == 1 {
            NumberStrip::LIT
        } else {
            NumberStrip::DARK
        }
    };
    pack_raw10(layout, |column, row| {
        let color = color_at(column, row);
        let level = match (column % 2, row % 2) {
            (0, 0) => color.red,
            (1, 1) => color.blue,
            _ => color.green,
        };
        level.min(WHITE_LEVEL)
    })
}

/// Гироскоп сцены: качания рукой или известная тряска (угол отсчитывается от первого кадра).
pub(super) fn gyro_model(motion: SyntheticMotion) -> impl Fn(i64) -> SensorSample + Copy {
    move |time_nanos| {
        let seconds = (time_nanos - FIRST_FRAME_NANOS) as f64 * 1e-9;
        match motion.shake_rate(seconds) {
            Some([x, y, z]) => triple(time_nanos, x, y, z),
            None => gyro_at(time_nanos),
        }
    }
}
