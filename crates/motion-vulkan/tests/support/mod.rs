#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "тестовая опора: падение — способ сообщить о провале; не все тесты берут все помощники"
)]

use camera_motion::image_align::{LumaPyramid, MosaicOrigin, MosaicView};
use camera_motion::{BufferPoint, ImageAlignConfig, MotionConfig, TargetToReference};
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::validation::ValidationMode;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

/// Чёрный уровень мозаики BGGR (как у основной камеры).
pub const BLACK: f32 = 64.0;

/// Контекст GPU с полной validation; нет GPU — паника, если не попросили пропуск явно.
pub fn gpu_context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. {SKIP_ENV}=1 — пропустить осознанно"),
    }
}

/// Проверяет, что Vulkan validation не зафиксировала ошибок.
pub fn assert_no_validation_errors(context: &GpuContext) {
    context.wait_idle().unwrap();
    let report = context.validation_report();
    assert_eq!(report.errors, 0, "ошибки validation: {report:?}");
}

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

    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1_u64 << 53) as f64
    }

    pub fn gaussian(&mut self) -> f64 {
        let first = self.uniform().max(1e-12);
        let second = self.uniform();
        (-2.0 * first.ln()).sqrt() * (std::f64::consts::TAU * second).cos()
    }
}

struct Wave {
    weight: f64,
    kx: f64,
    ky: f64,
    phase: f64,
}

/// Детерминированная текстурная сцена для тестов паритета (зеркало `camera-motion::image_align::test_scene`).
pub struct Scene {
    waves: Vec<Wave>,
}

impl Scene {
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
        let total_weight: f64 = self.waves.iter().map(|w| w.weight).sum();
        let sum: f64 = self
            .waves
            .iter()
            .map(|w| w.weight * (w.kx * x + w.ky * y + w.phase).sin())
            .sum();
        sum / total_weight
    }
}

/// Условия съёмки синтетического кадра.
#[derive(Clone, Copy)]
pub struct Capture {
    pub width: u32,
    pub height: u32,
    pub brightness_gain: f64,
    pub stripe_gain: f64,
    pub vertical_gain_tilt: f64,
    pub additive_glare: f64,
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

const SIGNAL_BASE: f64 = 200.0;
const SIGNAL_AMPLITUDE: f64 = 260.0;
const STRIPE_PERIOD_ROWS: f64 = 3072.0;
const BAYER_GAINS: [f64; 4] = [0.95, 1.0, 1.0, 1.05];

/// Рендерит мозаику `u16` (значения `0..=1023`), где `scene_point` задаёт отображение буфер→сцена.
pub fn render_mosaic(capture: &Capture, scene: &Scene, scene_point: &dyn Fn(f64, f64) -> (f64, f64)) -> Vec<u16> {
    let mut rng = Rng::new(capture.noise_seed);
    let mut samples = Vec::with_capacity((capture.width * capture.height) as usize);
    for y in 0..capture.height {
        let stripe_phase = std::f64::consts::TAU * f64::from(y) / STRIPE_PERIOD_ROWS;
        let stripe = 1.0 + (capture.stripe_gain - 1.0) * 0.5 * (1.0 + stripe_phase.sin());
        for x in 0..capture.width {
            let (sx, sy) = scene_point(f64::from(x) + 0.5, f64::from(y) + 0.5);
            let bayer_gain = BAYER_GAINS[((y % 2) * 2 + x % 2) as usize];
            let signal = (SIGNAL_BASE + SIGNAL_AMPLITUDE * scene.luminance(sx, sy)) * bayer_gain;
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

/// Упаковка RAW10 (MIPI: 4 отсчёта в 5 байт, младшие по 2 бита в 5-м байте).
pub fn pack_raw10(width: u32, height: u32, samples: &[u16]) -> Vec<u8> {
    assert!(width.is_multiple_of(4), "ширина RAW10 обязана быть кратна 4");
    let row_bytes = (width / 4) * 5;
    let mut out = vec![0_u8; (row_bytes * height) as usize];
    for y in 0..height {
        for q in 0..(width / 4) {
            let i = (y * width + q * 4) as usize;
            let p0 = samples[i].min(1023);
            let p1 = samples[i + 1].min(1023);
            let p2 = samples[i + 2].min(1023);
            let p3 = samples[i + 3].min(1023);
            let off = (y * row_bytes + q * 5) as usize;
            out[off] = (p0 >> 2) as u8;
            out[off + 1] = (p1 >> 2) as u8;
            out[off + 2] = (p2 >> 2) as u8;
            out[off + 3] = (p3 >> 2) as u8;
            out[off + 4] = ((p0 & 3) | ((p1 & 3) << 2) | ((p2 & 3) << 4) | ((p3 & 3) << 6)) as u8;
        }
    }
    out
}

pub fn config_with_levels(levels: u32, finest_level: u32) -> ImageAlignConfig {
    ImageAlignConfig {
        levels,
        finest_level,
        ..MotionConfig::default().image
    }
}

pub fn cpu_pyramid(
    samples: &[u16],
    width: u32,
    height: u32,
    origin: MosaicOrigin,
    config: &ImageAlignConfig,
) -> LumaPyramid {
    LumaPyramid::from_mosaic(
        MosaicView {
            samples,
            width,
            height,
            row_stride: width,
            black_level: [BLACK; 4],
            origin,
        },
        config,
    )
    .expect("эталонная пирамида CPU строится")
}

/// Максимальное расхождение двух отображений по углам, серединам сторон и центру кадра.
pub fn worst_corner_diff(
    a: &TargetToReference,
    b: &TargetToReference,
    width: u32,
    height: u32,
    origin: MosaicOrigin,
) -> f64 {
    let (ox, oy) = (f64::from(origin.left), f64::from(origin.top));
    let (w, h) = (f64::from(width), f64::from(height));
    let points = [
        (ox, oy),
        (ox + w, oy),
        (ox, oy + h),
        (ox + w, oy + h),
        (ox + w / 2.0, oy + h / 2.0),
        (ox + w / 2.0, oy),
        (ox, oy + h / 2.0),
    ];
    points
        .into_iter()
        .map(|(x, y)| {
            let pt = BufferPoint::new(x, y);
            let pa = a.map(pt);
            let pb = b.map(pt);
            (pa.x - pb.x).hypot(pa.y - pb.y)
        })
        .fold(0.0, f64::max)
}

/// Расхождение найденного отображения с аналитической истиной `truth(x, y)`.
pub fn worst_truth_error(
    transform: &TargetToReference,
    width: u32,
    height: u32,
    truth: &dyn Fn(f64, f64) -> (f64, f64),
) -> f64 {
    let (w, h) = (f64::from(width), f64::from(height));
    let points = [
        (0.0, 0.0),
        (w, 0.0),
        (0.0, h),
        (w, h),
        (w / 2.0, h / 2.0),
        (w / 2.0, 0.0),
        (0.0, h / 2.0),
    ];
    points
        .into_iter()
        .map(|(x, y)| {
            let found = transform.map(BufferPoint::new(x, y));
            let (ex, ey) = truth(x, y);
            (found.x - ex).hypot(found.y - ey)
        })
        .fold(0.0, f64::max)
}
