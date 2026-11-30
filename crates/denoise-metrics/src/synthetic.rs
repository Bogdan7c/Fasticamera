//! Синтетика для тестов: детерминированный генератор шума и сцена с градиентом яркости,
//! мелкими деталями и ровной половиной. Внешних крейтов нет.

use crate::integral::box_mean;
use crate::plane::{CfaChannel, CfaLayout, MosaicPlane};
use crate::reference::{CleanReference, ReferenceBuilder};

/// Генератор xorshift64* — простой и воспроизводимый.
pub(crate) struct TestRng(u64);

impl TestRng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut state = self.0;
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        self.0 = state;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Равномерное число строго внутри (0, 1).
    pub(crate) fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 + 0.5) / (1_u64 << 53) as f64
    }

    /// Нормальное N(0, 1) по Боксу — Мюллеру.
    pub(crate) fn gaussian(&mut self) -> f64 {
        let (first, second) = (self.uniform(), self.uniform());
        (-2.0 * first.ln()).sqrt() * (2.0 * std::f64::consts::PI * second).cos()
    }
}

/// Смещение дисперсии шума (шум чтения): σ² = OFFSET + SCALE·сигнал.
const NOISE_OFFSET: f32 = 1.0e-5;
/// Наклон дисперсии (дробовой шум).
const NOISE_SCALE: f32 = 4.0e-4;
/// Усиления цветов сцены: даёт цветную сцену, а не серую.
const GAIN_RED: f32 = 0.8;
const GAIN_GREEN: f32 = 1.0;
const GAIN_BLUE: f32 = 0.6;
/// Амплитуда мелких деталей относительно (0,15 + фон): детали растут со светом, как контраст.
const DETAIL_AMPLITUDE: f32 = 0.04;

pub(crate) struct SyntheticScene {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) layout: CfaLayout,
    /// Чистая мозаика без шума.
    pub(crate) clean: Vec<f32>,
}

impl SyntheticScene {
    /// Верхняя половина — мелкие детали (шахматка, полосы, «листва» из кругов), нижняя — ровная.
    /// По x плавный градиент 0,9·t²: есть все четыре зоны яркости.
    pub(crate) fn new(width: usize, height: usize, layout: CfaLayout) -> Self {
        Self::build(width, height, layout, true)
    }

    /// Сцена без мелких деталей — только градиент: на ней убранный шум не смешивается
    /// с потерянной фактурой.
    pub(crate) fn flat(width: usize, height: usize, layout: CfaLayout) -> Self {
        Self::build(width, height, layout, false)
    }

    fn build(width: usize, height: usize, layout: CfaLayout, with_detail: bool) -> Self {
        let (quad_width, quad_height) = (width / 2, height / 2);
        let mut rng = TestRng::new(7);
        let circles: Vec<(f64, f64, f64)> = (0..(quad_width * quad_height / 60))
            .map(|_| {
                (
                    rng.uniform() * quad_width as f64,
                    rng.uniform() * (quad_height / 2) as f64,
                    2.0 + rng.uniform() * 3.0,
                )
            })
            .collect();
        let mut clean = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let (quad_x, quad_y) = (x / 2, y / 2);
                let ramp = quad_x as f32 / (quad_width - 1) as f32;
                let base = 0.9 * ramp * ramp;
                let detail = if with_detail && quad_y < quad_height / 2 {
                    let checker = if (quad_x + quad_y) % 2 == 0 { 1.0 } else { -1.0 };
                    let stripes = if (quad_x / 3) % 2 == 0 { 1.0 } else { -1.0 };
                    let inside_circle = circles.iter().any(|&(cx, cy, radius)| {
                        let (dx, dy) = (quad_x as f64 - cx, quad_y as f64 - cy);
                        dx * dx + dy * dy < radius * radius
                    });
                    let foliage = if inside_circle { 0.5 } else { -0.5 };
                    (0.4 * checker + 0.3 * stripes + 0.3 * foliage) * DETAIL_AMPLITUDE * (0.15 + base)
                } else {
                    0.0
                };
                let gain = match layout.channel_at(x % 2, y % 2) {
                    CfaChannel::Red => GAIN_RED,
                    CfaChannel::Green => GAIN_GREEN,
                    CfaChannel::Blue => GAIN_BLUE,
                };
                clean.push((base + detail) * gain);
            }
        }
        Self {
            width,
            height,
            layout,
            clean,
        }
    }

    /// СКО шума одного отсчёта с чистым значением `signal`.
    pub(crate) fn noise_sigma(signal: f32) -> f32 {
        (NOISE_OFFSET + NOISE_SCALE * signal.max(0.0)).sqrt()
    }

    /// Новый независимый зашумлённый кадр.
    pub(crate) fn noisy_frame(&self, rng: &mut TestRng) -> MosaicPlane {
        let samples = self
            .clean
            .iter()
            .map(|&value| value + Self::noise_sigma(value) * rng.gaussian() as f32)
            .collect();
        self.mosaic(samples)
    }

    pub(crate) fn mosaic(&self, samples: Vec<f32>) -> MosaicPlane {
        MosaicPlane::new(self.width, self.height, self.layout, samples).unwrap()
    }

    /// Серия независимых кадров.
    pub(crate) fn series(&self, frame_count: usize, seed: u64) -> Vec<MosaicPlane> {
        let mut rng = TestRng::new(seed);
        (0..frame_count).map(|_| self.noisy_frame(&mut rng)).collect()
    }
}

/// Эталон из кадров.
pub(crate) fn reference_from(frames: &[MosaicPlane]) -> CleanReference {
    let mut builder = ReferenceBuilder::new();
    for frame in frames {
        builder.add_frame(frame).unwrap();
    }
    builder.finish().unwrap()
}

/// Поэлементное среднее кадров как мозаика (для «идеального шумодава», равного эталону).
pub(crate) fn mean_mosaic(frames: &[MosaicPlane]) -> Vec<f32> {
    let count = frames.len() as f32;
    (0..frames[0].samples().len())
        .map(|index| frames.iter().map(|frame| frame.samples()[index]).sum::<f32>() / count)
        .collect()
}

/// Размытие боксом каждой из четырёх «чётностей» мозаики отдельно (честный пространственный
/// шумодав по CFA: цвета не смешиваются).
pub(crate) fn blur_each_cfa_plane(frame: &MosaicPlane, radius: usize) -> Vec<f32> {
    let shape = frame.shape();
    let (plane_width, plane_height) = (shape.width / 2, shape.height / 2);
    let mut blurred = frame.samples().to_vec();
    for (offset_x, offset_y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let plane: Vec<f32> = (0..plane_height)
            .flat_map(|y| (0..plane_width).map(move |x| (x, y)))
            .map(|(x, y)| frame.samples()[(2 * y + offset_y) * shape.width + 2 * x + offset_x])
            .collect();
        let smooth = box_mean(&plane, plane_width, plane_height, radius);
        for y in 0..plane_height {
            for x in 0..plane_width {
                blurred[(2 * y + offset_y) * shape.width + 2 * x + offset_x] = smooth[y * plane_width + x];
            }
        }
    }
    blurred
}

/// Теоретическое СКО яркостного шума одного кадра в зоне: яркость — (R + G1 + G2 + B)/4,
/// независимые шумы отсчётов, значит σ² яркости = Σσ²/16; усредняем дисперсию по квадратам зоны.
pub(crate) fn expected_luma_noise_rms(
    scene: &SyntheticScene,
    zone_map: &crate::zones::ZoneMap,
    zone: crate::zones::Zone,
) -> f64 {
    let quad_width = scene.width / 2;
    let mut variance_sum = 0.0_f64;
    let mut quad_count = 0_usize;
    for quad_index in 0..(scene.width / 2) * (scene.height / 2) {
        if zone_map.zone_of(quad_index) != zone {
            continue;
        }
        let (quad_x, quad_y) = (quad_index % quad_width, quad_index / quad_width);
        let quad_variance: f64 = [(0, 0), (1, 0), (0, 1), (1, 1)]
            .iter()
            .map(|&(dx, dy)| {
                let signal = scene.clean[(2 * quad_y + dy) * scene.width + 2 * quad_x + dx];
                f64::from(SyntheticScene::noise_sigma(signal)).powi(2)
            })
            .sum();
        variance_sum += quad_variance / 16.0;
        quad_count += 1;
    }
    (variance_sum / quad_count as f64).sqrt()
}
