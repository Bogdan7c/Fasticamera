//! Синтетическая серия кадров RAW10 для строк стенда со стадией над мозаикой (план `denoise`, сессия 05, пакет G1).
//!
//! # Зачем не один повторяющийся кадр
//! Прежние работы стенда гонят ОДИН кадр по кругу: для цены слитого прохода это честно, а для временной стадии
//! (шумодав с памятью прошлых кадров) — вырожденно: память совпадает с кадром, проверка «объяснимо ли отличие шумом»
//! всегда отвечает «да», и ветки «сдвиг», «несовпадение», «смена экспозиции» не работают. Поэтому у строк со стадией —
//! серия из `frames` РАЗНЫХ кадров: сцена сдвигается на известный (дробный) сдвиг, у каждого кадра свой шум сенсора.
//! Прежние строки (без стадии) остаются на одном кадре и со своими отпечатками ([`super::SceneContent`]).
//!
//! # Как строится кадр `k`
//! * Сцена — непрерывная функция света `S(u, v)` в координатах сенсора (пиксели). Кадр `k` видит сцену, сдвинутую на
//!   `offset_k`: отсчёт `(x, y)` берёт `S(x + offset_k.dx, y + offset_k.dy)` каналом CFA САМОГО отсчёта `(x, y)`
//!   (сенсор стоит, движется сцена: фильтр пикселя не меняется). Поэтому чётный целый сдвиг даёт ровно сдвинутый кадр,
//!   а нечётный — уже другой цвет мозаики в том же месте сцены (как у настоящей камеры).
//! * «Натура» серии ([`SequenceScene::Natural`]) — те же градиенты и шашечки, что у [`super::SceneContent::Natural`], но
//!   текстура — гладкая (билинейная по решётке хэша), чтобы дробный сдвиг был осмыслен; наклон цвета по чётности
//!   отсчёта — как у одиночного кадра. Пробник ([`SequenceScene::Probe`]) задан по ячейкам 2×2, поэтому дробный сдвиг
//!   у него — «ближайшая ячейка» (кадры всё равно разные: шум свой).
//! * Путь сдвигов — замкнутый круг радиуса `path_radius_px`: `offset_k = (R·(1 − cos θ), R·sin θ)`, `θ = 2πk/N`,
//!   округлённый до 1/256 пикселя (точные числа для фактов и тестов). Кадр 0 — без сдвига; при чётном `N` кадр `N/2`
//!   сдвинут ровно на `(2R, 0)`. Круг замкнут: шаг «последний → первый» такой же, как прочие (нет скачка на круге).
//! * Экспозиция ([`SequenceExposure`]): постоянная или одна ступень с кадра `first_frame` (свет × `ratio` до обрезки
//!   белым кодом); на круге кадр 0 возвращает исходную экспозицию — это вторая ступень, и факты её называют.
//! * Шум ([`SequenceNoise`]): дисперсия в кодах `shot · сигнал + read²` (сигнал — коды над чёрным), гауссов, своё зерно у
//!   каждого кадра и отсчёта; итог округляется и обрезается в `0..=1023` (ниже чёрного — можно, как у АЦП).
//!
//! # Память
//! Кадры загружаются на GPU один раз при создании работы: `frames × шаг строки × высота` байт (4096×3072, 8 кадров —
//! 8 × 5120 × 3072 ≈ 120 МиБ; 4096×2304 — ≈ 90 МиБ). Учёт — [`super::memory`].

use camera_contract::geometry::PixelSize;
use gpu_vulkan::raw_mosaic_preview::reference::pack_raw10;

use super::bench_stage::{PlaneShift, SequenceNoiseFacts};
use super::error::SaturationWorkError;
use super::scene::{Raw10Frame, SENSOR_BLACK_CODE, SENSOR_WHITE_CODE, check_raw10_size};
use super::scene_probe::{probe_cell_light, probe_channel_of_sample};

/// Кадров серии по умолчанию: столько, чтобы память стадии (обычно 4–8 кадров) прошла через круг хотя бы раз.
pub const DEFAULT_SEQUENCE_FRAMES: usize = 8;
/// Радиус круга сдвигов по умолчанию, пиксели: шаг между соседними кадрами ≈ 0,77 px при 8 кадрах (дрожь руки),
/// наибольший сдвиг от кадра 0 — 2 px.
pub const DEFAULT_PATH_RADIUS_PX: f32 = 1.0;
/// Шаг округления сдвигов, доли пикселя: числа фактов точно представимы в f32.
const SHIFT_GRID_PER_PX: f64 = 256.0;
/// Байт, которым заполняется паддинг строки (как у одиночного кадра).
const PADDING_FILL_BYTE: u8 = 0xA5;
/// Сторона блока шашечек «натуры», пиксели (как у одиночного кадра).
const EDGE_BLOCK_PX: f64 = 64.0;
/// Амплитуда гладкой текстуры «натуры» от размаха сенсора (порядок шума одиночного кадра, ±1,2 %).
const TEXTURE_AMPLITUDE: f64 = 0.012;

/// Уровни шума сенсора серии в кодах RAW10 (не калибровка камеры: порядок «средний ISO» основной камеры).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensorNoiseLevels {
    /// Дробовой шум: дисперсия в кодах² на код сигнала над чёрным (у сигнала 500 кодов σ ≈ 15,8 кода при 0,5).
    pub shot_variance_per_code: f64,
    /// Шум чтения: σ в кодах.
    pub read_sigma_codes: f64,
}

impl SensorNoiseLevels {
    /// Умолчание серии: дробовой 0,5 код²/код, чтение σ = 2 кода (≈ 1,5 % размаха в средних тонах).
    pub const DEFAULT: Self = Self {
        shot_variance_per_code: 0.5,
        read_sigma_codes: 2.0,
    };

    /// Те же уровни в единицах нормированного сенсора `s = (raw − чёрный) / (белый − чёрный)`, до виньетирования и
    /// баланса: `var(s) = shot · s + read`.
    pub fn in_normalized_units(&self) -> SequenceNoiseFacts {
        let span = f64::from(SENSOR_WHITE_CODE - SENSOR_BLACK_CODE);
        SequenceNoiseFacts {
            shot_variance_per_unit: (self.shot_variance_per_code / span) as f32,
            read_variance: (self.read_sigma_codes * self.read_sigma_codes / (span * span)) as f32,
        }
    }
}

/// Шум кадров серии.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SequenceNoise {
    /// Без шума: кадры отличаются только сдвигом (тесты «кадр k = кадр 0, сдвинутый»).
    Off,
    /// Шум сенсора с этими уровнями.
    Sensor(SensorNoiseLevels),
}

impl SequenceNoise {
    /// Факты шума для стадии (у «без шума» — нули).
    pub fn facts(&self) -> SequenceNoiseFacts {
        match self {
            Self::Off => SequenceNoiseFacts {
                shot_variance_per_unit: 0.0,
                read_variance: 0.0,
            },
            Self::Sensor(levels) => levels.in_normalized_units(),
        }
    }
}

/// Ступень экспозиции серии.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExposureStep {
    /// С какого кадра серии свет умножен на `ratio` (кадры раньше — исходная экспозиция).
    pub first_frame: usize,
    /// Во сколько раз больше света (0,5 — вдвое темнее).
    pub ratio: f32,
}

/// Экспозиция кадров серии.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SequenceExposure {
    /// Одна экспозиция на всех кадрах.
    Constant,
    /// Одна ступень (см. [`ExposureStep`]).
    StepAt(ExposureStep),
}

impl SequenceExposure {
    /// Экспозиция кадра `frame` относительно кадра 0.
    pub fn relative_to_start(&self, frame: usize) -> f32 {
        match self {
            Self::Constant => 1.0,
            Self::StepAt(step) if frame >= step.first_frame => step.ratio,
            Self::StepAt(_) => 1.0,
        }
    }
}

/// Сцена серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceScene {
    /// «Натура» с гладкой текстурой (зерно текстуры).
    Natural {
        /// Зерно текстуры сцены (одно на всю серию: сцена одна, кадры — её сдвиги).
        seed: u32,
    },
    /// Сцена-пробник (рампа, насыщенные круги, шахматка); дробный сдвиг — ближайшая ячейка.
    Probe,
}

/// Настройки серии.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SequenceConfig {
    /// Число кадров (≥ 2).
    pub frames: usize,
    /// Сцена.
    pub scene: SequenceScene,
    /// Радиус круга сдвигов, пиксели (≥ 0; 0 — сцена стоит).
    pub path_radius_px: f32,
    /// Экспозиция.
    pub exposure: SequenceExposure,
    /// Шум сенсора.
    pub noise: SequenceNoise,
    /// Зерно шума (у кадра `k` — своё, производное от этого).
    pub noise_seed: u32,
}

impl Default for SequenceConfig {
    /// 8 кадров «натуры» по кругу радиуса 1 px, постоянная экспозиция, шум сенсора по умолчанию.
    fn default() -> Self {
        Self {
            frames: DEFAULT_SEQUENCE_FRAMES,
            scene: SequenceScene::Natural { seed: 1 },
            path_radius_px: DEFAULT_PATH_RADIUS_PX,
            exposure: SequenceExposure::Constant,
            noise: SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT),
            noise_seed: 0x5E9_0005,
        }
    }
}

impl SequenceConfig {
    /// Проверка без GPU и без синтеза.
    pub fn validate(&self) -> Result<(), SaturationWorkError> {
        if self.frames < 2 {
            return Err(SaturationWorkError::invalid_config(format!(
                "серия из {} кадров: временной стадии нужно хотя бы 2 разных кадра",
                self.frames
            )));
        }
        if !self.path_radius_px.is_finite() || self.path_radius_px < 0.0 {
            return Err(SaturationWorkError::invalid_config(format!(
                "радиус круга сдвигов {} px: нужен конечный и не меньше 0",
                self.path_radius_px
            )));
        }
        if let SequenceExposure::StepAt(step) = self.exposure
            && (!step.ratio.is_finite()
                || step.ratio <= 0.0
                || step.first_frame == 0
                || step.first_frame >= self.frames)
        {
            return Err(SaturationWorkError::invalid_config(format!(
                "ступень экспозиции {step:?}: кадр ступени в 1..{}, множитель конечный и > 0",
                self.frames
            )));
        }
        if let SequenceNoise::Sensor(levels) = self.noise
            && !(levels.shot_variance_per_code >= 0.0 && levels.read_sigma_codes >= 0.0)
        {
            return Err(SaturationWorkError::invalid_config(format!(
                "уровни шума {levels:?}: нужны неотрицательные числа"
            )));
        }
        Ok(())
    }

    /// Сдвиг сцены кадра `frame` от кадра 0 (см. модуль: круг, округлённый до 1/256 px).
    pub fn offset_of(&self, frame: usize) -> PlaneShift {
        let angle = std::f64::consts::TAU * (frame % self.frames) as f64 / self.frames as f64;
        let radius = f64::from(self.path_radius_px);
        let on_grid = |value: f64| ((value * SHIFT_GRID_PER_PX).round() / SHIFT_GRID_PER_PX) as f32;
        PlaneShift {
            dx: on_grid(radius * (1.0 - angle.cos())),
            dy: on_grid(radius * angle.sin()),
        }
    }

    /// Байт памяти GPU под все кадры серии размера `size` с паддингом строки `row_padding_bytes`.
    pub fn gpu_bytes(&self, size: PixelSize, row_padding_bytes: u32) -> u64 {
        let row_stride = u64::from(size.width / 4 * 5 + row_padding_bytes);
        self.frames as u64 * row_stride * u64::from(size.height)
    }
}

/// Строит все кадры серии (параллельно по кадрам: на телефоне — доли секунды на кадр 12 Мп, вне окна замера).
pub fn synthesize_sequence(
    config: &SequenceConfig,
    size: PixelSize,
    row_padding_bytes: u32,
) -> Result<Vec<Raw10Frame>, SaturationWorkError> {
    config.validate()?;
    check_raw10_size(size)?;
    let frames = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..config.frames)
            .map(|frame| scope.spawn(move || synthesize_frame(config, size, row_padding_bytes, frame)))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join())
            .collect::<Result<Vec<_>, _>>()
    });
    frames.map_err(|_| SaturationWorkError::invalid_config("поток синтеза кадра серии упал"))
}

/// Один кадр серии (см. модуль).
fn synthesize_frame(config: &SequenceConfig, size: PixelSize, row_padding_bytes: u32, frame: usize) -> Raw10Frame {
    let offset = config.offset_of(frame);
    let exposure = f64::from(config.exposure.relative_to_start(frame));
    let span = f64::from(SENSOR_WHITE_CODE - SENSOR_BLACK_CODE);
    let frame_seed = config.noise_seed ^ (frame as u32).wrapping_mul(0x9E37_79B9);
    let samples: Vec<u16> = (0..size.height)
        .flat_map(|y| (0..size.width).map(move |x| (x, y)))
        .map(|(x, y)| {
            let (scene_u, scene_v) = (f64::from(x) + f64::from(offset.dx), f64::from(y) + f64::from(offset.dy));
            let light = (scene_light(config.scene, scene_u, scene_v, x, y, size) * exposure).clamp(0.0, 1.0);
            let signal_codes = light * span;
            let noise_codes = match config.noise {
                SequenceNoise::Off => 0.0,
                SequenceNoise::Sensor(levels) => {
                    let variance = levels.shot_variance_per_code * signal_codes
                        + levels.read_sigma_codes * levels.read_sigma_codes;
                    variance.sqrt() * standard_normal(x, y, frame_seed)
                }
            };
            (f64::from(SENSOR_BLACK_CODE) + signal_codes + noise_codes)
                .round()
                .clamp(0.0, f64::from(SENSOR_WHITE_CODE)) as u16
        })
        .collect();
    let row_stride_bytes = size.width / 4 * 5 + row_padding_bytes;
    let bytes = pack_raw10(&samples, size.width, row_stride_bytes, PADDING_FILL_BYTE);
    Raw10Frame {
        width: size.width,
        height: size.height,
        row_stride_bytes,
        bytes,
        samples,
    }
}

/// Свет сцены в точке `(u, v)` для отсчёта сенсора `(x, y)` (канал CFA — по самому отсчёту), 0…1 до экспозиции.
fn scene_light(scene: SequenceScene, scene_u: f64, scene_v: f64, x: u32, y: u32, size: PixelSize) -> f64 {
    match scene {
        SequenceScene::Natural { seed } => natural_scene_light(scene_u, scene_v, x, y, size, seed),
        SequenceScene::Probe => {
            // Ячейка сцены под сдвинутой точкой; за краем кадра — край (сцена продолжается последней ячейкой).
            let cell = |coordinate: f64, extent: u32| (coordinate.floor().max(0.0) as u32).min(extent - 1) / 2;
            probe_cell_light(cell(scene_u, size.width), cell(scene_v, size.height), size)[probe_channel_of_sample(x, y)]
        }
    }
}

/// «Натура» серии: градиент, шашечки 64 px, наклон цвета по чётности ОТСЧЁТА и гладкая текстура.
fn natural_scene_light(scene_u: f64, scene_v: f64, x: u32, y: u32, size: PixelSize, seed: u32) -> f64 {
    let gradient =
        0.05 + 0.75 * scene_u / f64::from(size.width.max(2) - 1) + 0.10 * scene_v / f64::from(size.height.max(2) - 1);
    let block_parity = ((scene_u / EDGE_BLOCK_PX).floor() + (scene_v / EDGE_BLOCK_PX).floor()).rem_euclid(2.0);
    let edge = if block_parity == 0.0 { 0.06 } else { -0.06 };
    let tilt = 0.01 * f64::from((x & 1) + (y & 1));
    let texture = TEXTURE_AMPLITUDE * (smooth_texture(scene_u, scene_v, seed) * 2.0 - 1.0);
    (gradient + edge + tilt + texture).clamp(0.0, 1.0)
}

/// Билинейная интерполяция хэша по целой решётке: в целых точках — ровно значение хэша (сдвиг на целое — точен).
fn smooth_texture(scene_u: f64, scene_v: f64, seed: u32) -> f64 {
    let (left, top) = (scene_u.floor(), scene_v.floor());
    let (fraction_x, fraction_y) = (scene_u - left, scene_v - top);
    // Решётка — целые числа со знаком: точка за левым краем (отрицательный сдвиг) тоже определена.
    let lattice = |column: f64, row: f64| hash_unit(column as i64 as u32, row as i64 as u32, seed);
    let upper = lattice(left, top) * (1.0 - fraction_x) + lattice(left + 1.0, top) * fraction_x;
    let lower = lattice(left, top + 1.0) * (1.0 - fraction_x) + lattice(left + 1.0, top + 1.0) * fraction_x;
    upper * (1.0 - fraction_y) + lower * fraction_y
}

/// Хэш 0…1 по координатам и зерну (без состояния: кадр не зависит от порядка синтеза).
fn hash_unit(x: u32, y: u32, seed: u32) -> f64 {
    let mut state = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    state ^= state >> 15;
    state = state.wrapping_mul(0x2C1B_3C6D);
    state ^= state >> 12;
    state = state.wrapping_mul(0x297A_2D39);
    state ^= state >> 15;
    f64::from(state) / f64::from(u32::MAX)
}

/// Нормальное N(0, 1) по преобразованию Бокса — Мюллера из двух независимых хэшей отсчёта.
fn standard_normal(x: u32, y: u32, seed: u32) -> f64 {
    // Сдвиг на полшага: логарифм нуля не берётся.
    let first = (hash_unit(x, y, seed) * f64::from(u32::MAX) + 0.5) / (f64::from(u32::MAX) + 1.0);
    let second = hash_unit(x, y, seed ^ 0xA5A5_5A5A);
    (-2.0 * first.ln()).sqrt() * (std::f64::consts::TAU * second).cos()
}

#[cfg(test)]
#[path = "sequence_tests.rs"]
mod tests;
