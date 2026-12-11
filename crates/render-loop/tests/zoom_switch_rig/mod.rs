//! Стенд «переключение плана зума видеоцепочки не видно в файле» (сессия `11a`, пакет `P1c`).
//!
//! Настоящий `VulkanDisplayBackend` (RADV), взведённая видеоцепочка и синтетические кадры RAW с шумом: на каждый кадр
//! стенд читает назад картинку, с которой цепочка реально обработала кадр. «Чистый» прогон (кадры без шума) даёт
//! эталон того, как кадр ДОЛЖЕН выглядеть; ошибка шумного прогона против эталона на том же кадре и есть видимая в файле
//! неидеальность: шум, смаз и двоение от старой истории в новой сетке.

#![allow(
    dead_code,
    clippy::expect_used,
    clippy::panic,
    reason = "общий стенд интеграционных тестов: падение сигнализирует о провале"
)]

mod bumps;
pub mod metering;

use std::collections::HashMap;
use std::sync::Arc;

use camera_contract::geometry::{PixelSize, SensorOrientation};
use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use camera_contract::zoom::{ZoomFraming, ZoomRatio};
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use raw_frame_stream::{RawFrameLease, RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::video_zoom_plan::PlanKind;
use render_loop::viewfinder::VideoArmSpec;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent,
    ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderFraming,
};
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, ViewfinderReadback};
use video_contract::VideoFps;
use video_stabilization::VideoOrientationHint;

use metering::{SensorBox, automatic_exposure_links};

#[allow(unused_imports, reason = "общий стенд: каждый тест берёт своё подмножество")]
pub use bumps::{BUMP_GRID, Channel, centroid_near, centroid_near_of};

use crate::denoise_rig::{self, BLACK_LEVEL, READ_COEFF, SHOT_COEFF, WHITE_LEVEL};
use crate::lens_flip_rig::{
    BACK_SIZE, DISPLAY_SIZE, lens_catalog, offer_with_noise, passport_for, render_config, timing_at,
};
use crate::live_orientation_rig::{Bench, FRAME_STEP_NS, stabilized_spec};
use crate::support::{Journal, fake_surface};
use crate::video_path_rig::{RenderWithVideoSteps as _, arm, arm_spec};
use crate::viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use crate::vulkan_support::{headless_camera_backend_with_white_or_skip, held_white};

/// Файл `320×180` на сенсоре `512×384`: окно `1.0×` (512 px) в 1.6 раза крупнее файла — широкий план читает `AreaBox`
/// с шагом 1.6, а на зуме `2×` окно (256 px) уже файла — чёткий план читает 1:1.
pub const FILE: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: 320,
    height: 180,
};
/// Кадров покоя зума, после которых включается чёткий план: `300 мс` при 60 к/с — 18 кадров; с запасом.
pub const REST_FRAMES: usize = 24;
/// Размер кадра сенсора стенда.
pub const SENSOR: PixelSize = BACK_SIZE;

/// Яркая плашка сцены (по сенсору): видна только в ранних кадрах «исчезающей плашки» и нужна, чтобы по следу в
/// кадрах после смены плана найти двоение от старой истории.
const PATCH_X: std::ops::Range<u32> = 150..210;
const PATCH_Y: std::ops::Range<u32> = 120..170;

/// Мелкая слабоконтрастная текстура (по сенсору): на ней видно, как быстро чёткий план возвращает мелкую деталь,
/// которой в истории широкого плана нет.
const STRIPES_X: std::ops::Range<u32> = 310..380;
const STRIPES_Y: std::ops::Range<u32> = 150..200;

/// Стабилизация взвода стенда.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stabilization {
    /// Без стабилизации (кадр без окна стабилизатора).
    Off,
    /// Стандартная стабилизация с look-ahead; гироскоп стенда неподвижен (камера на штативе).
    StandardWithStillGyro,
}

/// Есть ли шум в кадрах сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneNoise {
    /// Шум по модели шума таблицы (`SHOT_COEFF`, `READ_COEFF`): разный у каждого кадра.
    Noisy,
    /// Кадры без шума: эталон картинки.
    Clean,
}

/// Какая сцена идёт в кадры стенда.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScenePattern {
    /// Текстура с мишенями (шум, смаз, двоение).
    Textured,
    /// Ровный тёмный фон и гладкие яркие пятна (гауссианы) в известных точках сенсора: центр тяжести пятна в файле
    /// показывает, куда легла точка сенсора (замер геометрии «точка сенсора — точка файла», кадры без шума). Пятна
    /// гладкие, поэтому решётка выборки (ячейки `2×2`, фазы Байера) не вносит в центр тяжести шума округления.
    Bumps(&'static [SensorBump]),
    /// Ровный тёмный тон внутри прямоугольника, яркое окружение вокруг (замер AE по окну зума, а не по полю плана).
    DarkWindow(SensorBox),
    /// Те же пятна, но сцена едет по сенсору: до кадра `pan_starts_after_frame` (счёт с `1`) пятна стоят в своих точках,
    /// на каждый кадр дальше сдвигаются на `px_per_frame` вправо (панорама камеры; гиро стенда нулевой, поэтому
    /// движение шумодав находит только по картинке).
    PanningBumps {
        bumps: &'static [SensorBump],
        px_per_frame: f64,
        pan_starts_after_frame: i64,
    },
}

/// Гладкое пятно на сенсоре: центр (`x`, `y`) в координатах границ пикселей и среднеквадратичная ширина `sigma`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensorBump {
    pub x: f64,
    pub y: f64,
    pub sigma: f64,
}

/// Яркость вершины пятна над фоном и фона сцены «пятна» (доля диапазона); пятно обрезано на `BUMP_RADIUS` сигм.
const BUMP_PEAK: f64 = 0.55;
const BUMP_BACKGROUND: f64 = 0.10;
const BUMP_RADIUS: f64 = 3.5;

/// Кадр сенсора сцены «пятна» без шума.
fn bumps_frame(bumps: &[SensorBump], shift_x: f64) -> Vec<u16> {
    let span = f64::from(WHITE_LEVEL - BLACK_LEVEL);
    let mut texels = vec![0_u16; (SENSOR.width * SENSOR.height) as usize];
    for y in 0..SENSOR.height {
        for x in 0..SENSOR.width {
            // Центр пикселя в координатах границ.
            let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let mut level = BUMP_BACKGROUND;
            for bump in bumps {
                let distance_sq = (cx - bump.x - shift_x).powi(2) + (cy - bump.y).powi(2);
                if distance_sq <= (BUMP_RADIUS * bump.sigma).powi(2) {
                    level += BUMP_PEAK * (-distance_sq / (2.0 * bump.sigma * bump.sigma)).exp();
                }
            }
            texels[(y * SENSOR.width + x) as usize] = (level * span + f64::from(BLACK_LEVEL)).round() as u16;
        }
    }
    texels
}

/// Сцена стенда: гладкая текстура на весь кадр (опора совмещения), в центре — штриховая мишень 4 px (деталь, на
/// которой видны смаз и двоение). Шум — по модели таблицы.
fn scene_frame(noise: SceneNoise, seed: u64, with_patch: bool) -> Vec<u16> {
    let width = SENSOR.width;
    let height = SENSOR.height;
    let span = f64::from(WHITE_LEVEL - BLACK_LEVEL);
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut next_unit = move || {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        ((state >> 32) as f64 + 0.5) / 4_294_967_296.0
    };
    let mut texels = vec![0_u16; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let in_bars = (216..296).contains(&x) && (160..224).contains(&y);
            let in_patch = with_patch && PATCH_X.contains(&x) && PATCH_Y.contains(&y);
            let in_stripes = STRIPES_X.contains(&x) && STRIPES_Y.contains(&y);
            let clean = if in_patch {
                0.85
            } else if in_stripes {
                // Мелкая слабоконтрастная текстура (полосы 2 px): широкий план её сглаживает, чёткий видит.
                if (x / 2) % 2 == 0 { 0.45 } else { 0.39 }
            } else if in_bars {
                if (x / 4) % 2 == 0 { 0.70 } else { 0.20 }
            } else {
                let fx = f64::from(x) / 11.0;
                let fy = f64::from(y) / 9.0;
                (0.40 + 0.25 * fx.sin() * fy.cos() + 0.12 * (fx * 2.3 + fy * 1.7).sin()).clamp(0.05, 0.85)
            };
            let channel = match (x % 2, y % 2) {
                (0, 0) => clean * 0.90,
                (1, 1) => clean * 1.05,
                _ => clean,
            };
            let value = if noise == SceneNoise::Noisy {
                let sigma = (SHOT_COEFF * channel + READ_COEFF).sqrt();
                let gauss =
                    (-2.0 * next_unit().max(1e-12).ln()).sqrt() * (2.0 * std::f64::consts::PI * next_unit()).cos();
                channel + sigma * gauss
            } else {
                channel
            };
            texels[(y * width + x) as usize] = (value * span + f64::from(BLACK_LEVEL))
                .round()
                .clamp(0.0, f64::from(WHITE_LEVEL)) as u16;
        }
    }
    texels
}

/// Импортёр кадров сцены: каждый кадр (по метке сенсора) генерируется со своим зерном шума.
struct SceneImporter {
    context: gpu_vulkan::context::GpuContext,
    noise: SceneNoise,
    pattern: ScenePattern,
    /// Последний кадр (счёт с `1`), на котором в сцене есть плашка; `None` — плашки нет вовсе.
    last_frame_with_patch: Option<i64>,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl CameraFrameImporter for SceneImporter {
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
        let frame_number = (sensor_ts - GRAY_TS) / FRAME_STEP_NS;
        let with_patch = self.last_frame_with_patch.is_some_and(|last| frame_number <= last);
        let texels = match self.pattern {
            ScenePattern::Textured => scene_frame(self.noise, sensor_ts as u64, with_patch),
            ScenePattern::Bumps(bumps) => bumps_frame(bumps, 0.0),
            ScenePattern::PanningBumps {
                bumps,
                px_per_frame,
                pan_starts_after_frame,
            } => bumps_frame(
                bumps,
                (frame_number - pan_starts_after_frame).max(0) as f64 * px_per_frame,
            ),
            ScenePattern::DarkWindow(dark) => metering::dark_window_frame(dark),
        };
        let source = SyntheticRaw16::new(&self.context, SENSOR.width, SENSOR.height, &texels)?;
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

/// Что стенд видел на одном кадре.
pub struct FrameShot {
    /// Какой план по зуму обработал кадр.
    pub kind: PlanKind,
    /// Сколько раз план менялся к этому кадру.
    pub switches: u64,
    /// Размер обработанной области, пиксели.
    pub processed: (u32, u32),
    /// Картинка цепочки, с которой кадр обработан.
    pub image: ViewfinderReadback,
    /// Время GPU видео-ISP последнего кадра, мкс (только справочно: зависит от нагрузки видеокарты).
    pub gpu_us: Option<u64>,
    /// Байт видеопамяти шумодава на этом кадре.
    pub denoise_gpu_bytes: u64,
}

/// Стенд видеоцепочки с кадрами сцены.
pub struct SwitchBench {
    pub bench: Bench,
}

impl SwitchBench {
    /// Взведённая видеоцепочка (`UnifiedVideoIsp`, 60 к/с, SDR) на сцене стенда. `None` — GPU недоступен.
    pub fn start(noise: SceneNoise) -> Option<Self> {
        Self::start_with_patch(noise, None)
    }

    /// То же, но на кадрах до `last_frame_with_patch` включительно (счёт с `1`) в сцене есть яркая плашка, дальше её
    /// нет: после смены плана след плашки в кадре — двоение от истории.
    pub fn start_with_patch(noise: SceneNoise, last_frame_with_patch: Option<i64>) -> Option<Self> {
        Self::start_with(noise, last_frame_with_patch, Stabilization::Off)
    }

    /// Полный вариант: плашка и режим стабилизации взвода.
    pub fn start_with(
        noise: SceneNoise,
        last_frame_with_patch: Option<i64>,
        stabilization: Stabilization,
    ) -> Option<Self> {
        Self::start_scene(noise, ScenePattern::Textured, last_frame_with_patch, stabilization)
    }

    /// Самый полный вариант: ещё и выбор сцены.
    pub fn start_scene(
        noise: SceneNoise,
        pattern: ScenePattern,
        last_frame_with_patch: Option<i64>,
        stabilization: Stabilization,
    ) -> Option<Self> {
        Self::start_scene_metered(noise, pattern, last_frame_with_patch, stabilization, None)
    }

    /// То же, но с автоэкспозицией: `Some(config)` включает AE (ящики с указанием «авто» заведены стендом), и диагностика
    /// видоискателя показывает замер сцены ([`Self::observed_scene_log2`]).
    pub fn start_scene_metered(
        noise: SceneNoise,
        pattern: ScenePattern,
        last_frame_with_patch: Option<i64>,
        stabilization: Stabilization,
        auto_exposure: Option<render_loop::config::AutoExposureConfig>,
    ) -> Option<Self> {
        let mut config = render_config();
        if let Some(auto_exposure) = auto_exposure {
            config.viewfinder.auto_exposure = auto_exposure;
        }
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_look_ahead_frames: crate::live_orientation_rig::LOOK_AHEAD as u32,
            ..RawFrameStreamConfig::default()
        });
        let motion = denoise_rig::FakeMotionSource::new(true);
        let mut backend = headless_camera_backend_with_white_or_skip(
            &config,
            stream.viewfinder(),
            Box::new(move |context| {
                Ok(Box::new(SceneImporter {
                    context: context.clone(),
                    noise,
                    pattern,
                    last_frame_with_patch,
                    entries: HashMap::new(),
                    counters: ImportCacheCounters::default(),
                }))
            }),
            held_white(MANUAL_KELVIN),
        )?;
        if auto_exposure.is_some() {
            backend = backend.with_auto_exposure(automatic_exposure_links());
        }
        backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
            .expect("surface");
        let passport = Arc::new(passport_for("2", SENSOR, SensorOrientation::Degrees90));
        let epoch = stream.producer().begin_stream(passport).epoch;
        let mut bench = Bench {
            backend,
            stream,
            epoch,
            returned: Arc::new(Returned::default()),
            journal,
            motion,
            frame_index: 0,
            sequence: 1,
            now_ns: GRAY_TS,
        };
        let spec = match stabilization {
            Stabilization::Off => arm_spec(
                FILE,
                VideoProbeColorMode::Sdr8,
                VideoFps::Fps60,
                VideoProbeChainMode::UnifiedVideoIsp,
            ),
            Stabilization::StandardWithStillGyro => VideoArmSpec {
                target_extent: FILE,
                ..stabilized_spec(VideoOrientationHint::Landscape0)
            },
        };
        arm(&mut bench.backend, spec);
        Some(Self { bench })
    }

    /// Зум приложения (`ratio`×) по центру кадра.
    pub fn set_zoom(&mut self, ratio: f32) {
        let command = ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Zoom(ZoomFraming {
                aspect: CropAspect::LongToShort { long: 16, short: 9 },
                facing: LensFacing::Back,
                ratio: ZoomRatio::new(ratio).expect("зум"),
                catalog: Arc::clone(&lens_catalog()),
            }),
            destination: FramingDestination::Configured,
        });
        assert_eq!(
            self.bench.backend.apply_viewfinder_command(command),
            ViewfinderCommandOutcome::Applied
        );
    }

    /// Зум `ratio`× вокруг точки `center` буфера сенсора (`None` — центр полезной области). Возвращает кадрирование, чтобы
    /// тест мог посчитать, где окно лежит на сенсоре.
    pub fn set_fixed_zoom(&mut self, ratio: f32, center: Option<(f32, f32)>) -> ViewfinderCrop {
        let crop = ViewfinderCrop {
            aspect: CropAspect::LongToShort { long: 16, short: 9 },
            zoom: ZoomFactor::new(ratio).expect("зум"),
            center: match center {
                Some((x, y)) => CropCenter::BufferPixel { x, y },
                None => CropCenter::ValidAreaCenter,
            },
        };
        let command = ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Fixed(crop),
            destination: FramingDestination::Configured,
        });
        assert_eq!(
            self.bench.backend.apply_viewfinder_command(command),
            ViewfinderCommandOutcome::Applied
        );
        crop
    }

    /// Один кадр камеры, тик рендера и снимок того, как кадр обработан.
    pub fn frame(&mut self) -> FrameShot {
        self.try_frame().expect("после кадра цепочка сообщает план по зуму")
    }

    /// Кадры, которые ещё лежат в очереди `look-ahead` стабилизатора, картинки не дают: `None`, пока первый кадр не
    /// дошёл до выдачи.
    pub fn frames_that_reached_output(&mut self, count: usize) -> Vec<FrameShot> {
        (0..count).filter_map(|_| self.try_frame()).collect()
    }

    fn try_frame(&mut self) -> Option<FrameShot> {
        let bench = &mut self.bench;
        bench.now_ns += FRAME_STEP_NS;
        bench.motion.push_zero_gyro_up_to(bench.now_ns);
        offer_with_noise(
            &bench.stream,
            bench.epoch,
            bench.now_ns,
            bench.sequence,
            &bench.returned,
        );
        bench.sequence += 1;
        crate::vulkan_support::assert_presented_or_skipped(
            bench
                .backend
                .render_with_video_steps(timing_at(bench.frame_index, bench.now_ns)),
        );
        bench.frame_index += 1;
        let probe = bench.probe();
        let plan = probe.video_zoom_plan?;
        let processed = probe.video_processed_extent?;
        let gpu_us = probe.video_isp_gpu_us_last;
        let image = bench.backend.read_video_output_image().expect("readback")?;
        let denoise_gpu_bytes = bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("vf")
            .denoise
            .denoise_gpu_bytes;
        Some(FrameShot {
            gpu_us,
            denoise_gpu_bytes,
            kind: plan.kind,
            switches: plan.switches,
            processed: (processed.width, processed.height),
            image,
        })
    }

    /// `count` кадров подряд.
    pub fn frames(&mut self, count: usize) -> Vec<FrameShot> {
        (0..count).map(|_| self.frame()).collect()
    }

    /// Счётчик перезапусков истории шумодава.
    pub fn denoise_restarts(&mut self) -> u64 {
        self.bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("vf")
            .denoise
            .frames_restarted
    }

    /// Сколько раз память шумодава перенесена в новую сетку (а не сброшена) при смене плана.
    pub fn denoise_grid_carries(&mut self) -> u64 {
        self.bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("vf")
            .denoise
            .frames_grid_carried
    }

    /// Следующий кадр камеры в книгу планов зума не записывается (как кадр, не проходивший приём): сессия берёт для него
    /// план соседа по потоку.
    pub fn leave_next_frame_out_of_plan_book(&mut self) {
        self.bench
            .backend
            .leave_next_video_frame_out_of_plan_book()
            .expect("сессия камеры присоединена");
    }

    pub fn finish(self) {
        self.bench.finish();
    }
}

/// Среднеквадратичная разница яркости двух картинок одного размера (по всей картинке).
pub fn rms_error(actual: &ViewfinderReadback, reference: &ViewfinderReadback) -> f64 {
    f64::from(denoise_rig::rms_luma_diff(actual, reference, (0.0, 1.0), (0.0, 1.0)))
}

/// То же в прямоугольнике `(x_frac, y_frac)` картинки: средина кадра с мишенью из полос.
pub fn rms_error_in_box(
    actual: &ViewfinderReadback,
    reference: &ViewfinderReadback,
    x_frac: (f32, f32),
    y_frac: (f32, f32),
) -> f64 {
    f64::from(denoise_rig::rms_luma_diff(actual, reference, x_frac, y_frac))
}

/// Гладкая область картинки файла без мишени и плашки: по ней видно шум, не смешанный с деталью.
pub const FLAT_BOX: ((f32, f32), (f32, f32)) = ((0.70, 0.92), (0.05, 0.17));
/// Область файла на зуме `2×` с мелкой текстурой.
pub const STRIPES_BOX: ((f32, f32), (f32, f32)) = ((0.74, 0.95), (0.25, 0.50));
/// Область файла, где на зуме `2×` лежит исчезающая плашка.
pub const PATCH_BOX: ((f32, f32), (f32, f32)) = ((0.10, 0.30), (0.05, 0.32));

/// Кадров на `1×` до зума: память успевает накопиться.
pub const WIDE_FRAMES: usize = 10;
/// Кадров после зума: покой зума, смена плана и устоявшийся чёткий план (плато шума).
pub const AFTER_ZOOM_FRAMES: usize = 4 + REST_FRAMES + 80;

/// Один прогон сцены: взвод на `1×`, `WIDE_FRAMES` кадров, зум `2×` и кадры до устоявшегося чёткого плана.
pub struct SwitchRun {
    pub shots: Vec<FrameShot>,
    /// Перезапусков памяти шумодава к моменту зума (первый кадр потока — один перезапуск).
    pub restarts_before_zoom: u64,
    pub restarts_at_end: u64,
    pub carries_at_end: u64,
}

impl SwitchRun {
    /// Прогон на сцене `noise` с плашкой до кадра `last_frame_with_patch` (см. [`SwitchBench::start_with_patch`]).
    pub fn play(noise: SceneNoise, last_frame_with_patch: Option<i64>) -> Option<Self> {
        let mut rig = SwitchBench::start_with_patch(noise, last_frame_with_patch)?;
        let mut shots = rig.frames(WIDE_FRAMES);
        let restarts_before_zoom = rig.denoise_restarts();
        rig.set_zoom(2.0);
        shots.extend(rig.frames(AFTER_ZOOM_FRAMES));
        let restarts_at_end = rig.denoise_restarts();
        let carries_at_end = rig.denoise_grid_carries();
        rig.finish();
        Some(Self {
            shots,
            restarts_before_zoom,
            restarts_at_end,
            carries_at_end,
        })
    }

    /// Номер (с нуля) первого кадра чёткого плана.
    pub fn first_sharp_index(&self) -> usize {
        self.shots
            .iter()
            .position(|shot| shot.kind == PlanKind::Sharp)
            .expect("за покой зума цепочка перешла на чёткий план")
    }
}

/// Ошибка кадра `index` шумного прогона против эталона в прямоугольнике `region`.
pub fn error_at(noisy: &SwitchRun, clean: &SwitchRun, index: usize, region: ((f32, f32), (f32, f32))) -> f64 {
    rms_error_in_box(&noisy.shots[index].image, &clean.shots[index].image, region.0, region.1)
}

/// Область файла на `1×`, лежащая внутри поля чёткого плана (там у переносимой истории есть данные).
pub const FLAT_BOX_WIDE: ((f32, f32), (f32, f32)) = ((0.20, 0.35), (0.20, 0.30));

/// Кадров на обратном пути до устоявшегося широкого плана.
pub const BACK_FRAMES: usize = 60;

impl SwitchRun {
    /// Прогон «туда и обратно»: зум `2×` до устоявшегося чёткого плана, затем обратно на `1×`. Возвращает кадры и
    /// индекс (с нуля) первого кадра после команды зума назад.
    pub fn play_round_trip(noise: SceneNoise) -> Option<(Self, usize)> {
        let mut rig = SwitchBench::start(noise)?;
        let mut shots = rig.frames(WIDE_FRAMES);
        rig.set_zoom(2.0);
        shots.extend(rig.frames(4 + REST_FRAMES + 40));
        let back_index = shots.len();
        let restarts_before_zoom = rig.denoise_restarts();
        rig.set_zoom(1.0);
        shots.extend(rig.frames(BACK_FRAMES));
        let restarts_at_end = rig.denoise_restarts();
        let carries_at_end = rig.denoise_grid_carries();
        rig.finish();
        Some((
            Self {
                shots,
                restarts_before_zoom,
                restarts_at_end,
                carries_at_end,
            },
            back_index,
        ))
    }
}

/// Сдвиг картинки `next` относительно `previous` в пикселях файла `(x, y)`: положительный — картинка уехала вправо/вниз.
///
/// Ищет минимум суммы квадратов разностей по сдвигам `-3..=3` пикселя в центре кадра и уточняет параболой по каждой оси
/// (долевая часть). Для неподвижной сцены без шума даёт `≈ 0`; шаг сетки ISP, не совпавший у двух планов, дал бы долю
/// пикселя.
pub fn image_shift(previous: &ViewfinderReadback, next: &ViewfinderReadback) -> (f64, f64) {
    assert_eq!((previous.width, previous.height), (next.width, next.height));
    let luma = |image: &ViewfinderReadback, x: i32, y: i32| -> f64 {
        let pixel = image.pixels[(y as u32 * image.width + x as u32) as usize];
        f64::from(pixel[0] + pixel[1] + pixel[2]) / 3.0
    };
    let margin = 12;
    let (width, height) = (previous.width as i32, previous.height as i32);
    let cost = |dx: i32, dy: i32| -> f64 {
        let mut sum = 0.0;
        for y in margin..height - margin {
            for x in margin..width - margin {
                let diff = luma(next, x + dx, y + dy) - luma(previous, x, y);
                sum += diff * diff;
            }
        }
        sum
    };
    // Положение минимума по одной оси с параболическим уточнением; `along` даёт цену при целом сдвиге.
    let refine = |along: &dyn Fn(i32) -> f64| -> f64 {
        let best = (-3..=3)
            .min_by(|&a, &b| along(a).total_cmp(&along(b)))
            .expect("сдвиги не пусты");
        if best == -3 || best == 3 {
            return f64::from(best);
        }
        let (before, centre, after) = (along(best - 1), along(best), along(best + 1));
        let curvature = before - 2.0 * centre + after;
        if curvature.abs() < 1e-30 {
            return f64::from(best);
        }
        // Знак: картинка `next` в точке `+d` повторяет `previous`, значит картинка уехала на `-d`.
        -(f64::from(best) + 0.5 * (before - after) / curvature)
    };
    (refine(&|dx| cost(dx, 0)), refine(&|dy| cost(0, dy)))
}
