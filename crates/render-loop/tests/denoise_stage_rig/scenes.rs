//! Сцены стенда сводок шумодава: кадры Байера (BGGR) с шумом по модели таблицы устройства, где известно, что и как
//! движется. Кадр — чистая функция номера и метки сенсора: «включённый» и «выключенный» прогоны одного теста получают
//! побитово одни и те же кадры (зерно шума — метка сенсора).

#![allow(
    dead_code,
    clippy::expect_used,
    reason = "общий стенд интеграционных тестов: каждый тест берёт своё подмножество помощников"
)]

use crate::denoise_rig::{BLACK_LEVEL, READ_COEFF, SHOT_COEFF, WHITE_LEVEL};
use crate::zoom_switch_rig::GeneratedFrame;

/// Детерминированный ГПСЧ N(0, 1) (Бокс–Мюллер), зерно — метка сенсора кадра.
struct Gauss(u64);

impl Gauss {
    fn new(seed: i64) -> Self {
        Self((seed as u64) ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (((self.0 >> 32) as f64) + 0.5) / 4_294_967_296.0
    }

    fn next(&mut self) -> f64 {
        let u1 = self.unit().max(1e-12);
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Строит кадр по «чистой» яркости `clean(x, y)` в долях диапазона (до цветового наклона Байера) и добавляет шум.
pub fn noisy_frame(frame: &GeneratedFrame, clean: impl Fn(f64, f64) -> f64) -> Vec<u16> {
    frame_with_noise(frame, NoiseMode::Noisy, clean)
}

/// Есть ли в кадре шум.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseMode {
    /// Шум по модели таблицы устройства.
    Noisy,
    /// Эталон: тот же кадр без шума.
    Clean,
}

/// То же с выбором: шум или эталон без шума.
pub fn frame_with_noise(frame: &GeneratedFrame, mode: NoiseMode, clean: impl Fn(f64, f64) -> f64) -> Vec<u16> {
    let (width, height) = (frame.sensor.width, frame.sensor.height);
    let span = f64::from(WHITE_LEVEL - BLACK_LEVEL);
    let mut gauss = Gauss::new(frame.sensor_ns);
    let mut texels = vec![0_u16; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let level = clean(f64::from(x), f64::from(y)).clamp(0.02, 0.95);
            let channel = match (x % 2, y % 2) {
                (0, 0) => level * 0.90,
                (1, 1) => level * 1.05,
                _ => level,
            };
            let sigma = (SHOT_COEFF * channel + READ_COEFF).sqrt();
            let value = match mode {
                NoiseMode::Noisy => channel + sigma * gauss.next(),
                NoiseMode::Clean => channel,
            };
            texels[(y * width + x) as usize] = (value * span + f64::from(BLACK_LEVEL))
                .round()
                .clamp(0.0, f64::from(WHITE_LEVEL)) as u16;
        }
    }
    texels
}

/// Гладкая текстура на весь кадр (та же формула, что у сцены стенда зума): опора совмещения плиток.
pub fn texture(x: f64, y: f64) -> f64 {
    let (fx, fy) = (x / 11.0, y / 9.0);
    (0.40 + 0.25 * fx.sin() * fy.cos() + 0.12 * (fx * 2.3 + fy * 1.7).sin()).clamp(0.05, 0.85)
}

/// Статичная текстура без движения: кадры отличаются только шумом.
pub fn static_texture(frame: &GeneratedFrame) -> Vec<u16> {
    noisy_frame(frame, texture)
}

/// Квадрат, который едет вправо: сторона и шаг (пиксели сенсора), начало — кадр 1.
pub const MOVER_SIDE: f64 = 96.0;
pub const MOVER_STEP_PX: f64 = 7.0;
pub const MOVER_X0: f64 = 40.0;
pub const MOVER_Y0: f64 = 150.0;

/// Прямоугольник движущейся части на кадре `number` (сенсор): `[x0, y0, x1, y1)`.
pub fn mover_rect(number: i64) -> [f64; 4] {
    let x0 = MOVER_X0 + MOVER_STEP_PX * (number - 1) as f64;
    [x0, MOVER_Y0, x0 + MOVER_SIDE, MOVER_Y0 + MOVER_SIDE]
}

/// Случайная яркость блока `3×3` пикселя: текстура, привязанная к предмету (кроме краёв, у предмета нет ровных мест, где
/// сдвиг был бы не виден).
fn block_level(block_x: i64, block_y: i64) -> f64 {
    let mut state =
        (block_x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (block_y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    state ^= state >> 29;
    state = state.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    state ^= state >> 32;
    0.25 + 0.5 * ((state & 0xFFFF) as f64 / 65_535.0)
}

/// Текстура и текстурный квадрат-предмет, едущий вправо; всё остальное стоит.
pub fn moving_square(frame: &GeneratedFrame) -> Vec<u16> {
    let [x0, y0, x1, y1] = mover_rect(frame.number);
    noisy_frame(frame, |x, y| {
        if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
            block_level(((x - x0) / 3.0).floor() as i64, ((y - y0) / 3.0).floor() as i64)
        } else {
            texture(x, y)
        }
    })
}

/// Ровный фон и слабая полосатая «заплатка», которая сдвигается на долю пикселя за кадр.
pub const PATCH_RECT: [f64; 4] = [180.0, 130.0, 300.0, 250.0];
pub const PATCH_SHIFT_PX_PER_FRAME: f64 = 0.35;
pub const PATCH_PERIOD_PX: f64 = 7.0;
pub const PATCH_AMPLITUDE: f64 = 0.10;
pub const FLAT_LEVEL: f64 = 0.35;

/// Гладкая текстура-«рамка» вокруг (для совмещения плиток) не нужна: фон ровный, как у стенда зума без движения.
pub fn hidden_blend_patch(frame: &GeneratedFrame) -> Vec<u16> {
    let shift = PATCH_SHIFT_PX_PER_FRAME * (frame.number - 1) as f64;
    let [x0, y0, x1, y1] = PATCH_RECT;
    noisy_frame(frame, |x, y| {
        if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
            FLAT_LEVEL + PATCH_AMPLITUDE * (2.0 * std::f64::consts::PI * (x - shift) / PATCH_PERIOD_PX).sin()
        } else {
            FLAT_LEVEL
        }
    })
}

/// Резкий сдвиг всей сцены: кадр, на котором камера «прыгает», и величина прыжка (пиксели сенсора).
pub const JUMP_AT_FRAME: i64 = 16;
pub const JUMP_PX: f64 = 48.0;
/// Ровное окно сцены (до прыжка): по нему меряют шум выхода. Окно едет вместе со сценой.
pub const FLAT_WINDOW: [f64; 4] = [100.0, 80.0, 400.0, 310.0];

/// Текстура с ровным окном; с кадра `JUMP_AT_FRAME` вся сцена сдвинута на `JUMP_PX` вправо (гироскоп стенда неподвижен,
/// поэтому прыжок «неожиданный»: предсказание гироскопа его не знает).
pub fn abrupt_shift(frame: &GeneratedFrame) -> Vec<u16> {
    abrupt_shift_with(frame, NoiseMode::Noisy)
}

/// Эталон той же сцены без шума: что цепочка должна выдать, если шум полностью подавлен.
pub fn abrupt_shift_clean(frame: &GeneratedFrame) -> Vec<u16> {
    abrupt_shift_with(frame, NoiseMode::Clean)
}

fn abrupt_shift_with(frame: &GeneratedFrame, mode: NoiseMode) -> Vec<u16> {
    let shift = if frame.number >= JUMP_AT_FRAME { JUMP_PX } else { 0.0 };
    let [x0, y0, x1, y1] = FLAT_WINDOW;
    frame_with_noise(frame, mode, |x, y| {
        let (sx, sy) = (x - shift, y);
        if (x0..x1).contains(&sx) && (y0..y1).contains(&sy) {
            0.40
        } else {
            texture(sx, sy)
        }
    })
}
