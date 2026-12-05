//! Генератор синтетических сырых кадров и метрики качества картинки для стенда `denoise_rig`.

#![allow(
    clippy::expect_used,
    dead_code,
    reason = "вспомогательный модуль интеграционных тестов: падение == провал теста"
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use raw_frame_stream::RawFrameLease;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, ViewfinderReadback};
use shell_contract::surface::SurfaceSize;

/// 512×384 хватает пирамиде `ScreenPreview` (`finest_level=2`, 4 уровня, ≥4 пикселя в плитке на уровне 3).
pub const FRAME_SIZE: PixelSize = PixelSize::new(512, 384);
/// Логический размер экрана меньше развёрнутого сенсора (384×512), чтобы `ScreenSize` делал реальный AreaBox.
pub const SURFACE_SIZE: SurfaceSize = SurfaceSize {
    width_px: 144,
    height_px: 192,
};
pub const BLACK_LEVEL: u16 = 64;
pub const WHITE_LEVEL: u16 = 1023;

/// Шум синтетической сцены совпадает с `test_noise_table()`.
pub const SHOT_COEFF: f64 = 0.0025;
pub const READ_COEFF: f64 = 0.00018;

/// Описание синтетического кадра RAW16 для `PatternedImporter`.
#[derive(Debug, Clone, Copy)]
pub struct FrameSpec {
    pub seed: u64,
    /// Движущийся яркий квадрат `(x, y)` в координатах сцены (`None` — сцена статична).
    pub moving_box: Option<(u32, u32)>,
    /// Глобальный сдвиг сцены `(dx, dy)` в пикселях сенсора относительно якоря.
    pub shift_px: (i32, i32),
    /// Добавить гауссов шум согласно `(SHOT_COEFF, READ_COEFF)`.
    pub add_noise: bool,
    /// Добавить мишень из контрастных вертикальных полос 6 пкс (`x in 64..160, y in 260..340`) для проверки деталей.
    pub detail_bars: bool,
    /// Переопределить уровень ровной середины (`0.35` по умолчанию), например для проверки смены линзы.
    pub flat_override: Option<f64>,
    /// Насыщенный нейтрально-белый участок (`x in 280..360, y in 120..200`, `WHITE_LEVEL`) для проверки highlight fallback.
    pub highlight_patch: bool,
    /// Общий множитель яркости всей сцены (`1.0` по умолчанию; например `0.25` для тёмного окружающего света перед вспышкой).
    pub scene_scale: f64,
}

impl Default for FrameSpec {
    fn default() -> Self {
        Self {
            seed: 1,
            moving_box: None,
            shift_px: (0, 0),
            add_noise: true,
            detail_bars: false,
            flat_override: None,
            highlight_patch: false,
            scene_scale: 1.0,
        }
    }
}

/// Детерминированный ГПСЧ с распределением N(0, 1) (Бокс–Мюллер).
struct Rng(u64);
impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (self.0 >> 32) as u32
    }
    fn uniform_01(&mut self) -> f64 {
        (f64::from(self.next_u32()) + 0.5) / 4_294_967_296.0
    }
    fn gaussian(&mut self) -> f64 {
        let u1 = self.uniform_01().max(1e-12);
        let u2 = self.uniform_01();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Строит синтетический кадр `512×384` BGGR с:
/// - ровной нейтральной серединой (`x in 64..256, y in 96..224`) для замера σ до/после;
/// - высокотекстурной рамкой вокруг середины для надёжного схождения `InlineAlignmentSession`;
/// - тёмной полосой near-black (`x in 320..448, y in 260..360`, сигнал `0.045`);
/// - опциональными контрастными полосами `6` пкс (`detail_bars`) в `x in 64..160, y in 260..340`;
/// - опциональным движущимся ярким квадратом `28×28` в `moving_box`.
pub fn generate_raw_frame(spec: FrameSpec) -> Vec<u16> {
    let w = FRAME_SIZE.width;
    let h = FRAME_SIZE.height;
    let span = f64::from(WHITE_LEVEL - BLACK_LEVEL);
    let mut rng = Rng(spec.seed ^ 0x9E37_79B9_7F4A_7C15);
    let mut raw = vec![0_u16; (w * h) as usize];

    for y in 0..h {
        for x in 0..w {
            let sx = x as i32 + spec.shift_px.0;
            let sy = y as i32 + spec.shift_px.1;
            let in_flat_mid = (64..256).contains(&sx) && (96..224).contains(&sy);
            let in_highlight = spec.highlight_patch && (280..360).contains(&sx) && (120..200).contains(&sy);
            let in_dark_strip = (320..448).contains(&sx) && (260..360).contains(&sy);
            let in_detail_bars = spec.detail_bars && (64..160).contains(&sx) && (260..340).contains(&sy);
            let in_moving = spec.moving_box.is_some_and(|(bx, by)| {
                let bx = bx as i32;
                let by = by as i32;
                (bx..(bx + 28)).contains(&sx) && (by..(by + 28)).contains(&sy)
            });

            if in_highlight {
                raw[(y * w + x) as usize] = WHITE_LEVEL;
                continue;
            }

            let clean = if in_moving {
                0.82
            } else if in_flat_mid {
                spec.flat_override.unwrap_or(0.35)
            } else if in_dark_strip {
                0.045
            } else if in_detail_bars {
                // Чередование полос шагом 6 пикселей: резкий контраст 0.20 / 0.70, не пересекается с flat/dark.
                if (sx.div_euclid(6)) % 2 == 0 { 0.70 } else { 0.20 }
            } else {
                let fx = f64::from(sx) / 11.0;
                let fy = f64::from(sy) / 9.0;
                (0.40 + 0.25 * fx.sin() * fy.cos() + 0.12 * (fx * 2.3 + fy * 1.7).sin()).clamp(0.05, 0.85)
            };
            let clean = (clean * spec.scene_scale).clamp(0.0, 0.98);

            // На ровных и текстурных участках лёгкий tint в BGGR, чтобы ChromaOnly тоже снижал цветной шум.
            let channel_clean = match (x % 2, y % 2) {
                (0, 0) => clean * 0.90,
                (1, 1) => clean * 1.05,
                _ => clean,
            };
            let sigma = (SHOT_COEFF * channel_clean.max(0.0) + READ_COEFF).sqrt();
            let val = if spec.add_noise {
                channel_clean + sigma * rng.gaussian()
            } else {
                channel_clean
            };
            let code = (val * span + f64::from(BLACK_LEVEL))
                .round()
                .clamp(0.0, f64::from(WHITE_LEVEL)) as u16;
            raw[(y * w + x) as usize] = code;
        }
    }
    raw
}

pub struct PatternedImporter {
    pub context: GpuContext,
    pub specs: Arc<Mutex<HashMap<i64, FrameSpec>>>,
    pub entries: HashMap<i64, (SyntheticRaw16, u64)>,
    pub counters: ImportCacheCounters,
}

impl CameraFrameImporter for PatternedImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let sensor_ts = lease.passport().sensor_timestamp.as_nanos();
        if let Some((source, last_use)) = self.entries.get_mut(&sensor_ts) {
            *last_use = submission.0;
            self.counters.hits += 1;
            return Ok(source.source());
        }
        self.counters.misses += 1;
        let spec = self
            .specs
            .lock()
            .expect("замок")
            .get(&sensor_ts)
            .copied()
            .unwrap_or_default();
        let texels = generate_raw_frame(spec);
        let source = SyntheticRaw16::new(&self.context, FRAME_SIZE.width, FRAME_SIZE.height, &texels)?;
        let mosaic = source.source();
        self.entries.insert(sensor_ts, (source, submission.0));
        Ok(mosaic)
    }

    fn retire_completed(&mut self, completed: SubmissionSerial) {
        self.entries.retain(|_, (_, last_use)| *last_use > completed.0);
    }

    fn release_all_imports_gpu_idle(&mut self) {
        self.entries.clear();
    }

    fn imports_alive(&self) -> usize {
        self.entries.len()
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

/// Вычисляет среднее и стандартное отклонение яркости `(R+G+B)/3` и цветности `(R-G, B-G)` по прямоугольнику картинки.
pub struct PatchStats {
    pub mean_luma: f32,
    pub std_luma: f32,
    pub std_chroma: f32,
}

pub fn measure_patch_normalized(img: &ViewfinderReadback, x_frac: (f32, f32), y_frac: (f32, f32)) -> PatchStats {
    let x0 = (img.width as f32 * x_frac.0).round() as u32;
    let x1 = ((img.width as f32 * x_frac.1).round() as u32).min(img.width);
    let y0 = (img.height as f32 * y_frac.0).round() as u32;
    let y1 = ((img.height as f32 * y_frac.1).round() as u32).min(img.height);

    let mut lumas = Vec::new();
    let mut rg = Vec::new();
    let mut bg = Vec::new();
    for y in y0..y1 {
        for x in x0..x1 {
            let p = img.pixels[(y * img.width + x) as usize];
            lumas.push((p[0] + p[1] + p[2]) / 3.0);
            rg.push(p[0] - p[1]);
            bg.push(p[2] - p[1]);
        }
    }
    let stats = |vals: &[f32]| -> (f32, f32) {
        let n = vals.len() as f32;
        let mean = vals.iter().sum::<f32>() / n;
        let var = vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n;
        (mean, var.sqrt())
    };
    let (mean_luma, std_luma) = stats(&lumas);
    let (_, std_rg) = stats(&rg);
    let (_, std_bg) = stats(&bg);
    PatchStats {
        mean_luma,
        std_luma,
        std_chroma: 0.5 * (std_rg + std_bg),
    }
}

/// Среднеквадратичная разница яркости (RMS) двух кадров в прямоугольнике `(x_frac, y_frac)`.
pub fn rms_luma_diff(a: &ViewfinderReadback, b: &ViewfinderReadback, x_frac: (f32, f32), y_frac: (f32, f32)) -> f32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let x0 = (a.width as f32 * x_frac.0).round() as u32;
    let x1 = ((a.width as f32 * x_frac.1).round() as u32).min(a.width);
    let y0 = (a.height as f32 * y_frac.0).round() as u32;
    let y1 = ((a.height as f32 * y_frac.1).round() as u32).min(a.height);
    let mut sum_sq = 0.0_f64;
    let mut count = 0_u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = (y * a.width + x) as usize;
            let la = f64::from(a.pixels[idx][0] + a.pixels[idx][1] + a.pixels[idx][2]) / 3.0;
            let lb = f64::from(b.pixels[idx][0] + b.pixels[idx][1] + b.pixels[idx][2]) / 3.0;
            let diff = la - lb;
            sum_sq += diff * diff;
            count += 1;
        }
    }
    (sum_sq / (count.max(1) as f64)).sqrt() as f32
}
