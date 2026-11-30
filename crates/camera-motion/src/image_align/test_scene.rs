//! Синтетическая сцена для тестов совмещения: детерминированная фактура (сумма синусоид с
//! фиксированным зерном) и сборка из неё мозаики BGGR с чёрным, шумом и яркостными искажениями.
//! Своё ГПСЧ: сторонние крейты случайности не нужны и не подключаются.

use super::{LumaPyramid, MosaicOrigin, MosaicView};
use crate::config::{ImageAlignConfig, MotionConfig};

/// Чёрный уровень мозаики (как у основной камеры).
pub const BLACK: f32 = 64.0;

/// Простой детерминированный генератор (xorshift64*).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Равномерное число в [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1_u64 << 53) as f64
    }

    /// Стандартное нормальное (Бокс–Мюллер).
    pub fn gaussian(&mut self) -> f64 {
        let first = self.uniform().max(1e-12);
        let second = self.uniform();
        (-2.0 * first.ln()).sqrt() * (std::f64::consts::TAU * second).cos()
    }
}

/// Одна плоская волна фактуры.
struct Wave {
    /// Вклад волны в сумму (крупные волны весят больше: у настоящих сцен много плавных переходов).
    weight: f64,
    kx: f64,
    ky: f64,
    phase: f64,
}

/// Гладкая детерминированная сцена: яркость в точке буфера, значения в пределах [−1, 1].
pub struct Scene {
    waves: Vec<Wave>,
}

impl Scene {
    /// Двенадцать волн длиной 40–260 пикселей буфера (фактура) и четыре крупные длиной 500–1200
    /// (плавные переходы яркости, как небо или стена): без крупных волн наклон усиления и мерцание
    /// почти не влияют на оценку сдвига, и тесты яркостной поправки были бы слепыми.
    pub fn textured() -> Self {
        let mut rng = Rng::new(20_240_611);
        let waves = (0..16)
            .map(|index| {
                let is_large = index >= 12;
                let wavelength = if is_large {
                    500.0 + 700.0 * rng.uniform()
                } else {
                    40.0 + 220.0 * rng.uniform()
                };
                let direction = std::f64::consts::TAU * rng.uniform();
                let wave_number = std::f64::consts::TAU / wavelength;
                Wave {
                    weight: if is_large { 2.5 } else { 1.0 },
                    kx: wave_number * direction.cos(),
                    ky: wave_number * direction.sin(),
                    phase: std::f64::consts::TAU * rng.uniform(),
                }
            })
            .collect();
        Self { waves }
    }

    /// Мелкая сильная фактура: шестнадцать волн длиной 10–22 пикселя буфера (2–5 пикселей уровня 1).
    /// Весь кадр «текстурный», участков без фактуры нет — на нём оценка шума по самой картинке
    /// загрязняется сигналом сильнее всего.
    pub fn fine_textured() -> Self {
        let mut rng = Rng::new(7_770_042);
        let waves = (0..16)
            .map(|_| {
                let wavelength = 10.0 + 12.0 * rng.uniform();
                let direction = std::f64::consts::TAU * rng.uniform();
                let wave_number = std::f64::consts::TAU / wavelength;
                Wave {
                    weight: 1.0,
                    kx: wave_number * direction.cos(),
                    ky: wave_number * direction.sin(),
                    phase: std::f64::consts::TAU * rng.uniform(),
                }
            })
            .collect();
        Self { waves }
    }

    pub fn luminance(&self, x: f64, y: f64) -> f64 {
        let total_weight: f64 = self.waves.iter().map(|wave| wave.weight).sum();
        let sum: f64 = self
            .waves
            .iter()
            .map(|wave| wave.weight * (wave.kx * x + wave.ky * y + wave.phase).sin())
            .sum();
        sum / total_weight
    }
}

/// Как снят кадр: размер, искажения яркости и шум.
#[derive(Clone, Copy)]
pub struct Capture {
    pub width: u32,
    pub height: u32,
    /// Общий множитель яркости (изменение экспозиции).
    pub brightness_gain: f64,
    /// Яркостные полосы по строкам (как мерцание света при rolling shutter): плавная волна с периодом
    /// 3072 строки (порядок периода мерцания 100–120 Гц при времени чтения кадра 10–16 мс);
    /// яркость меняется от 1 до этого множителя (1 — без полос).
    pub stripe_gain: f64,
    /// Линейный наклон усиления сверху вниз: на нижней строке усиление больше, чем на верхней, на эту
    /// долю (0 — нет наклона). Идеальный случай для проверки наклона усиления в модели плитки.
    pub vertical_gain_tilt: f64,
    /// Добавка ко всем отсчётам (засветка), единицы АЦП.
    pub additive_glare: f64,
    /// Среднеквадратичный шум одного отсчёта.
    pub noise_sigma: f64,
    pub noise_seed: u64,
}

impl Capture {
    pub fn clean(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            brightness_gain: 1.0,
            stripe_gain: 1.0,
            vertical_gain_tilt: 0.0,
            additive_glare: 0.0,
            noise_sigma: 0.0,
            noise_seed: 1,
        }
    }
}

/// Постоянная часть и размах сигнала одного отсчёта (сумма с чёрным остаётся ≪ 1023).
const SIGNAL_BASE: f64 = 200.0;
const SIGNAL_AMPLITUDE: f64 = 260.0;

/// Период яркостных полос в строках мозаики.
const STRIPE_PERIOD_ROWS: f64 = 3072.0;

/// Усиление отсчётов в квадрате BGGR: слегка разное, как у настоящих цветных фильтров.
const BAYER_GAINS: [f64; 4] = [0.95, 1.0, 1.0, 1.05];

/// Мозаика кадра. `scene_point` — для центра отсчёта цели (в пикселях буфера) возвращает точку
/// сцены, которую он видит (это и есть истинное соответствие «цель → опорный кадр»).
pub fn render_mosaic(capture: &Capture, scene: &Scene, scene_point: &dyn Fn(f64, f64) -> (f64, f64)) -> Vec<u16> {
    let mut rng = Rng::new(capture.noise_seed);
    let mut samples = Vec::with_capacity((capture.width * capture.height) as usize);
    for y in 0..capture.height {
        let stripe_phase = std::f64::consts::TAU * f64::from(y) / STRIPE_PERIOD_ROWS;
        let stripe = 1.0 + (capture.stripe_gain - 1.0) * 0.5 * (1.0 + stripe_phase.sin());
        for x in 0..capture.width {
            let (scene_x, scene_y) = scene_point(f64::from(x) + 0.5, f64::from(y) + 0.5);
            let bayer_gain = BAYER_GAINS[((y % 2) * 2 + x % 2) as usize];
            let signal = (SIGNAL_BASE + SIGNAL_AMPLITUDE * scene.luminance(scene_x, scene_y)) * bayer_gain;
            let tilt = 1.0 + capture.vertical_gain_tilt * (f64::from(y) / f64::from(capture.height) - 0.5);
            let value = f64::from(BLACK)
                + signal * capture.brightness_gain * stripe * tilt
                + capture.additive_glare
                + capture.noise_sigma * rng.gaussian();
            samples.push(value.round().clamp(0.0, 1023.0) as u16);
        }
    }
    samples
}

/// Настройки по умолчанию с `levels` уровнями; последний уровень уточнения — по умолчанию, если он
/// помещается в пирамиду, иначе нулевой.
pub fn config_with_levels(levels: u32) -> ImageAlignConfig {
    let defaults = MotionConfig::default().image;
    ImageAlignConfig {
        levels,
        finest_level: if defaults.finest_level < levels {
            defaults.finest_level
        } else {
            0
        },
        ..defaults
    }
}

/// Мозаика → пирамида через настоящий `from_mosaic` (настройки — [`config_with_levels`]).
pub fn pyramid_of(samples: &[u16], capture: &Capture, levels: u32) -> LumaPyramid {
    pyramid_with_config(
        samples,
        capture,
        &config_with_levels(levels),
        MosaicOrigin::BUFFER_CORNER,
    )
}

/// Мозаика → пирамида под настройки `config` с началом мозаики `origin`.
pub fn pyramid_with_config(
    samples: &[u16],
    capture: &Capture,
    config: &ImageAlignConfig,
    origin: MosaicOrigin,
) -> LumaPyramid {
    let view = MosaicView {
        samples,
        width: capture.width,
        height: capture.height,
        row_stride: capture.width,
        black_level: [BLACK; 4],
        origin,
    };
    LumaPyramid::from_mosaic(view, config).expect("синтетический кадр строится")
}
