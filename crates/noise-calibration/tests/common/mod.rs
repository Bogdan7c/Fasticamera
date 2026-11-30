//! Синтетические серии для тестов замера шума.
//!
//! Серии пишутся НАСТОЯЩИМ `raw_series::SeriesWriter` во временный каталог и читаются тем же путём, что и
//! реальные: проверяется весь маршрут «файл серии → распаковка RAW10 → статистика → отчёт». Шум —
//! гауссов с дисперсией `S·x + O` в нормированных единицах (по каналам свои `S`, `O`), с квантованием
//! до целых DN; ГПСЧ детерминированный.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, NoiseModelCoefficients, NoiseProfile,
    StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::lens_shading::{
    LensShadingCalibration, LensShadingCalibrationState, LensShadingGainGrid, NotCalibratedReason, ValidAreaOnSensor,
};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use noise_calibration::SeriesEntry;
use raw_series::{
    BufferLayout, ClosingFacts, EnvironmentFacts, FrameHeader, RecordingEnvironment, RegionRequest, RequestedSeries,
    SeriesId, SeriesLength, SeriesOrigin, SeriesStamp, SeriesStart, SeriesTermination, SeriesWriter, ThermalFacts,
};
use shell_contract::clock::BoottimeNanos;

/// Размер буфера камеры в тестах.
pub const BUFFER_SIZE: u32 = 128;
/// Шаг строки RAW10: 128 px = 160 байт плюс 8 байт хвоста (шаг отличается от плотной строки).
pub const ROW_STRIDE: u32 = 168;
/// Сторона области замера.
pub const REGION_SIZE: u32 = 64;
/// Чёрный и белый уровни, как у телефона.
pub const BLACK: f64 = 64.0;
pub const WHITE: f64 = 1023.0;
pub const RANGE: f64 = WHITE - BLACK;

/// Временный каталог теста.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "noise-calibration-test-{}-{label}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Уборка после теста; ошибка здесь не влияет на проверяемый результат.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Детерминированный ГПСЧ (xorshift64*) с гауссом по Боксу — Мюллеру.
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
        ((self.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    pub fn gauss(&mut self) -> f64 {
        let (u1, u2) = (self.uniform(), self.uniform());
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Пара `(S, O)` канала.
pub type Channel = (f64, f64);

/// Истинный шум по позициям квадрата 2×2 (порядок `QuadPosition`).
pub const TRUE_NOISE: [Channel; 4] = [(1.0e-3, 2.0e-6), (1.2e-3, 2.4e-6), (0.9e-3, 1.8e-6), (1.1e-3, 2.2e-6)];

/// Что записать в паспорт кадров как «профиль телефона».
#[derive(Clone)]
pub enum ProfileInFrames {
    /// Профиля нет.
    Absent,
    /// Профиль с этими коэффициентами.
    Given([Channel; 4]),
}

/// Мерцание света: множитель сигнала `1 + φ(t, строка)`.
#[derive(Clone, Copy)]
pub struct Flicker {
    /// Амплитуда по строкам (фаза строки зависит от кадра).
    pub row_amplitude: f64,
    /// Амплитуда яркости кадра целиком.
    pub frame_amplitude: f64,
}

/// Дефекты для закрытого объектива.
#[derive(Clone, Default)]
pub struct DarkSpec {
    /// Горячие пиксели: координаты в буфере.
    pub hot_pixels: Vec<(u32, u32)>,
    /// На сколько DN горячий пиксель выше чёрного.
    pub hot_offset_dn: f64,
    /// Добавочный шум горячих пикселей (σ, DN): у настоящих горячих пикселей дисперсия выше нормальной.
    pub hot_extra_sigma_dn: f64,
    /// «Застрявшие» пиксели (значение не меняется): координаты и значение.
    pub stuck_pixels: Vec<(u32, u32, u16)>,
    /// Сдвиг чёрного сенсора относительно паспорта, DN.
    pub black_shift_dn: f64,
    /// σ неподвижного узора по пикселям (DSNU), DN.
    pub fixed_pattern_sigma_dn: f64,
}

/// Рецепт синтетической серии.
#[derive(Clone)]
pub struct SeriesRecipe {
    pub series_id: String,
    pub scene: &'static str,
    pub camera: &'static str,
    pub iso: u32,
    pub frames: usize,
    /// Базовый нормированный сигнал позиции со множителем 1.
    pub base_signal: f64,
    /// Доля линейного изменения сигнала по `x` (0 — ровно): даёт много корзин в одной серии.
    pub ramp: f64,
    /// Множитель сигнала по позициям квадрата (разная реакция каналов).
    pub channel_scale: [f64; 4],
    /// Истинный шум, из которого генерируются отсчёты.
    pub truth: [Channel; 4],
    pub profile: ProfileInFrames,
    pub flicker: Option<Flicker>,
    /// σ добавки к целой строке кадра (шум строк, аддитивный), DN.
    pub row_noise_sigma_dn: f64,
    pub dark: DarkSpec,
    /// Калибровка виньетирования потока.
    pub lens_shading: Option<LensShadingGrid>,
    /// Доля «шумных» пикселей: у каждого `period`-го пикселя (по `x·7 + y·13`) дисперсия во столько раз больше.
    pub noisy_pixels: Option<NoisyPixels>,
    /// Устройство в манифесте серии: `Производитель Модель`.
    pub device: &'static str,
    pub seed: u64,
}

/// Неоднородный шум: часть пикселей шумит сильнее остальных при том же сигнале.
#[derive(Clone, Copy)]
pub struct NoisyPixels {
    /// Каждый `period`-й пиксель по `(x·7 + y·13) % period == 0` шумный.
    pub period: u32,
    /// Во сколько раз дисперсия шумного пикселя выше нормальной.
    pub variance_factor: f64,
}

/// Сетка усилений виньетирования над буфером (3×3: углы и центр).
#[derive(Clone)]
pub struct LensShadingGrid {
    pub corner_gain: f32,
}

impl SeriesRecipe {
    /// Серия ровного поля на камере 2 с верным профилем.
    pub fn flat(series_id: &str, iso: u32, base_signal: f64, seed: u64) -> Self {
        Self {
            series_id: series_id.to_owned(),
            scene: "flat_field",
            camera: "2",
            iso,
            frames: 64,
            base_signal,
            ramp: 0.5,
            channel_scale: [0.6, 1.0, 1.0, 0.5],
            truth: TRUE_NOISE,
            profile: ProfileInFrames::Given(TRUE_NOISE),
            flicker: None,
            row_noise_sigma_dn: 0.0,
            dark: DarkSpec::default(),
            lens_shading: None,
            noisy_pixels: None,
            device: "TestMaker T-1000",
            seed,
        }
    }

    /// Серия закрытого объектива (света нет).
    pub fn closed_lens(series_id: &str, iso: u32, seed: u64) -> Self {
        Self {
            scene: "lens_covered",
            base_signal: 0.0,
            ramp: 0.0,
            ..Self::flat(series_id, iso, 0.0, seed)
        }
    }

    /// Строка индекса для этой серии.
    pub fn index_entry(&self) -> SeriesEntry {
        SeriesEntry {
            series_id: self.series_id.clone(),
            scene: self.scene.to_owned(),
            camera: self.camera.to_owned(),
            kind: "crops_center_corner_top_left_512".to_owned(),
            iso: Some(self.iso),
            exposure_ns: Some(16_000_000),
        }
    }
}

/// Упаковка плотной плоскости 128×128 отсчётов в RAW10 с шагом `ROW_STRIDE`.
pub fn pack_raw10(samples: &[u16]) -> Vec<u8> {
    let width = BUFFER_SIZE as usize;
    let mut bytes = vec![0xA5u8; ROW_STRIDE as usize * width];
    for row in 0..width {
        for group in 0..width / 4 {
            let base = row * ROW_STRIDE as usize + group * 5;
            let mut low_bits = 0u8;
            for pixel in 0..4 {
                let value = samples[row * width + group * 4 + pixel];
                bytes[base + pixel] = (value >> 2) as u8;
                low_bits |= ((value & 0b11) as u8) << (2 * pixel);
            }
            bytes[base + 4] = low_bits;
        }
    }
    bytes
}

fn lens_shading_state(grid: Option<&LensShadingGrid>) -> LensShadingCalibrationState {
    let Some(grid) = grid else {
        return LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera);
    };
    let corner = grid.corner_gain;
    let side = (1.0 + corner) / 2.0;
    // Сетка 3×3: углы — corner_gain, середины сторон — среднее, центр — 1.
    let at = |gain: f32| [gain; 4];
    let points = vec![
        at(corner),
        at(side),
        at(corner),
        at(side),
        at(1.0),
        at(side),
        at(corner),
        at(side),
        at(corner),
    ];
    let size = PixelSize::new(BUFFER_SIZE, BUFFER_SIZE);
    LensShadingCalibrationState::Calibrated(Arc::new(LensShadingCalibration {
        camera: camera_id("2"),
        active_array: size,
        grid: LensShadingGainGrid::new(3, 3, points).expect("сетка"),
    }))
}

fn stream_passport(lens_shading: LensShadingCalibrationState) -> Arc<StreamPassport> {
    let size = PixelSize::new(BUFFER_SIZE, BUFFER_SIZE);
    Arc::new(StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(size),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [BLACK as u32; 4],
            white_level: WHITE as u32,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        lens_shading,
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    })
}

fn frame_header(recipe: &SeriesRecipe, sequence: u64) -> FrameHeader {
    let profile = match &recipe.profile {
        ProfileInFrames::Absent => None,
        ProfileInFrames::Given(channels) => Some(NoiseProfile(
            channels.map(|(scale, offset)| NoiseModelCoefficients { scale, offset }),
        )),
    };
    let timestamp = SensorTimestamp::from_nanos(5_000_000_000 + 16_666_667 * sequence as i64);
    FrameHeader {
        sequence: FrameSequence(sequence),
        sensor_timestamp: timestamp,
        capture: FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(sequence as i64),
                sensor_timestamp: Some(timestamp),
                exposure_time: Some(Duration::from_millis(16)),
                sensitivity_iso: Some(recipe.iso),
                reported_frame_duration: None,
                rolling_shutter_skew: None,
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
            },
            color: CaptureColorHints {
                dynamic_black_level: Some([BLACK as f32; 4]),
                dynamic_white_level: Some(WHITE as u32),
                noise_profile: profile,
                ..CaptureColorHints::default()
            },
        }),
    }
}

/// Синтез одного кадра: плоскость отсчётов буфера.
fn synthesize_frame(recipe: &SeriesRecipe, frame: usize, rng: &mut Rng, fixed_pattern: &[f64]) -> Vec<u16> {
    let size = BUFFER_SIZE as usize;
    let mut samples = vec![0u16; size * size];
    let frame_phase = frame as f64;
    for y in 0..size {
        // Мультипликативная яркость строки (мерцание) и аддитивная добавка строки (шум строк).
        let brightness = recipe.flicker.map_or(1.0, |flicker| {
            1.0 + flicker.row_amplitude * (2.0 * std::f64::consts::PI * (y as f64 / 40.0 + frame_phase * 0.37)).sin()
                + flicker.frame_amplitude * (2.0 * std::f64::consts::PI * frame_phase * 0.113 + 1.0).sin()
        });
        let row_offset_dn = recipe.row_noise_sigma_dn * rng.gauss();
        for x in 0..size {
            let position = (y % 2) * 2 + (x % 2);
            let ramp = 1.0 + recipe.ramp * (2.0 * x as f64 / size as f64 - 1.0);
            let signal = recipe.base_signal * recipe.channel_scale[position] * ramp * brightness;
            let (shot, read) = recipe.truth[position];
            let noisy_factor = recipe.noisy_pixels.map_or(1.0, |noisy| {
                if (x as u32 * 7 + y as u32 * 13).is_multiple_of(noisy.period) {
                    noisy.variance_factor
                } else {
                    1.0
                }
            });
            let sigma_dn = ((shot * signal.max(0.0) + read) * noisy_factor).sqrt() * RANGE;
            let black = BLACK + recipe.dark.black_shift_dn;
            let mut value =
                black + RANGE * signal + sigma_dn * rng.gauss() + row_offset_dn + fixed_pattern[y * size + x];
            if recipe.dark.hot_pixels.contains(&(x as u32, y as u32)) {
                value += recipe.dark.hot_offset_dn + recipe.dark.hot_extra_sigma_dn * rng.gauss();
            }
            samples[y * size + x] = value.round().clamp(0.0, WHITE) as u16;
        }
    }
    for &(x, y, stuck) in &recipe.dark.stuck_pixels {
        samples[y as usize * size + x as usize] = stuck;
    }
    samples
}

/// Пишет серию в `root/<series_id>` настоящим писателем формата v1.
pub fn write_series(root: &Path, recipe: &SeriesRecipe) {
    let size = PixelSize::new(BUFFER_SIZE, BUFFER_SIZE);
    let center = PixelRect {
        left: 32,
        top: 32,
        size: PixelSize::new(REGION_SIZE, REGION_SIZE),
    };
    let corner = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(REGION_SIZE, REGION_SIZE),
    };
    let regions = vec![
        RegionRequest::crop("center", center),
        RegionRequest::crop("corner_top_left", corner),
    ];
    let start = SeriesStart {
        series_id: SeriesId(recipe.series_id.clone()),
        origin: SeriesOrigin::Scenario {
            name: "test".to_owned(),
        },
        requested: RequestedSeries {
            length: SeriesLength::Frames {
                count: recipe.frames as u32,
            },
            regions,
        },
        environment: RecordingEnvironment {
            app_build: "test".to_owned(),
            device: recipe.device.to_owned(),
        },
        stream: stream_passport(lens_shading_state(recipe.lens_shading.as_ref())),
        buffer: BufferLayout {
            format: RawFormat::Raw10,
            width: size.width,
            height: size.height,
            row_stride_bytes: ROW_STRIDE,
            buffer_bytes: u64::from(ROW_STRIDE) * u64::from(size.height),
        },
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(4_000_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: facts(),
    };
    let mut writer = SeriesWriter::create(&root.join(&recipe.series_id), start).expect("создать серию");
    let mut rng = Rng::new(recipe.seed);
    // Неподвижный узор — один на серию: одинаков во всех кадрах.
    let fixed_pattern: Vec<f64> = (0..(BUFFER_SIZE * BUFFER_SIZE) as usize)
        .map(|_| recipe.dark.fixed_pattern_sigma_dn * rng.gauss())
        .collect();
    for frame in 0..recipe.frames {
        let samples = synthesize_frame(recipe, frame, &mut rng, &fixed_pattern);
        writer
            .write_frame(frame_header(recipe, frame as u64), &pack_raw10(&samples))
            .expect("записать кадр");
    }
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
        })
        .expect("закрыть серию");
}

fn facts() -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: Some(ThermalFacts {
            status: "none".to_owned(),
            headroom: Some(0.5),
        }),
        free_space_bytes: Some(10_000_000_000),
    }
}

/// Записывает все серии и возвращает их строки индекса.
pub fn write_all(root: &Path, recipes: &[SeriesRecipe]) -> Vec<SeriesEntry> {
    recipes
        .iter()
        .map(|recipe| {
            write_series(root, recipe);
            recipe.index_entry()
        })
        .collect()
}

/// Настройки для малых синтетических областей: корзины пошире и населённость поменьше.
pub fn small_region_settings() -> noise_calibration::AnalysisSettings {
    noise_calibration::AnalysisSettings {
        min_pixels_per_bin: 150,
        bin_log_step: 1.5,
        worker_threads: std::num::NonZeroUsize::MIN,
        ..noise_calibration::AnalysisSettings::default()
    }
}

/// Уровни сигнала ровного поля: ноль (даёт тёмную корзину и шум чтения), затем возрастающие (по ним собирается зависимость дисперсии от сигнала).
pub const LIGHT_LEVELS: [f64; 5] = [0.0, 0.03, 0.1, 0.25, 0.45];

/// Набор серий ровного поля на одном ISO с разными уровнями света.
pub fn flat_ladder(prefix: &str, iso: u32, customize: impl Fn(&mut SeriesRecipe)) -> Vec<SeriesRecipe> {
    LIGHT_LEVELS
        .iter()
        .enumerate()
        .map(|(index, level)| {
            let mut recipe = SeriesRecipe::flat(&format!("{prefix}_{index}"), iso, *level, 100 + index as u64);
            customize(&mut recipe);
            recipe
        })
        .collect()
}
