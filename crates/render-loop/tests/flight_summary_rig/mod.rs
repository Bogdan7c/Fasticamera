//! Стенд сводки шейдера видео-хвоста (flight-recorder 01a): настоящий `VulkanDisplayBackend` (RADV, headless) с
//! синтетическим сенсором, у которого содержимое кадра известно, и подставным кодером. Цепочка полноразмерная
//! (`1280×720`): на кадре `128×72` рабочих групп хвоста всего 2×9 и сетка 4×4 урезалась бы до 2×4 (см. `VideoFastIsp`).
//!
//! Что даёт стенд: кадр номер `i` показывает сцену `scenes[pick(i)]`; сцена — равномерный фон и, возможно,
//! прямоугольник пересвета в координатах СЕНСОРА. Так тест знает, где в кадре должна быть сводка, и отличает
//! «сводка своего кадра» от «сводки соседнего».

#![allow(dead_code, reason = "каждый тест берёт своё подмножество помощников")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use camera_contract::geometry::{PixelRect, PixelSize};
use frame_journal::JournalSink;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use raw_frame_stream::{RawFrameLease, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{RecordBoundary, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent};
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, VulkanDisplayBackend};
use serde_json::Value;
use video_contract::VideoFps;

use super::flight_journal_rig::JournalFile;
use super::support::{Journal, fake_surface};
use super::video_path_rig::{
    EncoderLog, RecordingSink, RenderWithVideoSteps as _, arm_and_attach_sink, arm_spec, stop_and_disarm,
    wake_until_viewfinder_queue_is_empty,
};
use super::viewfinder_rig::{
    CellValues, FRAME_STEP_NANOS, GRAY_TS, MANUAL_KELVIN, Returned, bggr_sample, flush_encoder_presents,
    frame_timestamp, offer, stream_passport, timing,
};
use super::vulkan_support::{assert_no_validation_errors, headless_camera_backend_with_white_or_skip, held_white};

/// Сенсор стенда: `4:3`, из него видеоцепочка берёт кадр `16:9`.
pub const SENSOR: PixelSize = PixelSize::new(1920, 1440);
/// Размер выхода цепочки (и кодера).
pub const VIDEO_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: 1280,
    height: 720,
};

/// Размеры стенда: сенсор и выход цепочки (он же цель кодера).
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub sensor: PixelSize,
    pub extent: VideoProbeTargetExtent,
}

impl Geometry {
    /// Умолчание большинства тестов: `1280×720` из сенсора `1920×1440`.
    pub const DEFAULT: Self = Self {
        sensor: SENSOR,
        extent: VIDEO_EXTENT,
    };
    /// `4K` из сенсора `3840×2880`: единственный размер, на котором сетка 1×1 отвергается защитой суммы яркости.
    pub const UHD_4K: Self = Self {
        sensor: PixelSize::new(3840, 2880),
        extent: VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        },
    };
}

/// Прямоугольник в координатах сенсора: `x0 <= x < x1`, `y0 <= y < y1`.
#[derive(Debug, Clone, Copy)]
pub struct SensorRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl SensorRect {
    fn contains(self, x: u32, y: u32) -> bool {
        (self.x0..self.x1).contains(&x) && (self.y0..self.y1).contains(&y)
    }
}

/// Сцена кадра: равномерный фон и, возможно, прямоугольник другого значения (пересвет).
#[derive(Debug, Clone, Copy)]
pub struct Scene {
    pub background: CellValues,
    pub patch: Option<(SensorRect, CellValues)>,
}

impl Scene {
    /// Равномерный кадр.
    pub fn flat(background: CellValues) -> Self {
        Self {
            background,
            patch: None,
        }
    }

    /// Фон и прямоугольник `rect` со значением `patch`.
    pub fn with_patch(background: CellValues, rect: SensorRect, patch: CellValues) -> Self {
        Self {
            background,
            patch: Some((rect, patch)),
        }
    }

    fn texels(self, sensor: PixelSize) -> Vec<u16> {
        (0..sensor.height)
            .flat_map(|y| {
                (0..sensor.width).map(move |x| {
                    let cell = match self.patch {
                        Some((rect, patch)) if rect.contains(x, y) => patch,
                        _ => self.background,
                    };
                    bggr_sample(cell, x, y)
                })
            })
            .collect()
    }
}

/// Какая сцена у кадра номер `index` (чистая функция номера: стенд ничего не запоминает).
pub type ScenePick = fn(usize) -> usize;

/// Импортёр: кадр номер `index` (по метке сенсора) — сцена `scenes[pick(index)]`. Мозаика каждой сцены строится один
/// раз и переиспользуется (кадры с одной сценой читают одну картинку).
struct SceneImporter {
    context: GpuContext,
    sensor: PixelSize,
    scenes: Vec<Scene>,
    pick: ScenePick,
    built: HashMap<usize, SyntheticRaw16>,
    counters: ImportCacheCounters,
}

impl CameraFrameImporter for SceneImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        _submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let sensor_ts = lease.passport().sensor_timestamp.as_nanos();
        let index = usize::try_from((sensor_ts - GRAY_TS) / FRAME_STEP_NANOS)
            .map_err(|_| CameraImportError::Platform(format!("метка {sensor_ts} раньше начала стенда")))?;
        let scene_id = (self.pick)(index);
        if let Some(built) = self.built.get(&scene_id) {
            self.counters.hits += 1;
            return Ok(built.source());
        }
        self.counters.misses += 1;
        let scene = *self
            .scenes
            .get(scene_id)
            .ok_or_else(|| CameraImportError::Platform(format!("нет сцены {scene_id}")))?;
        let source = SyntheticRaw16::new(
            &self.context,
            self.sensor.width,
            self.sensor.height,
            &scene.texels(self.sensor),
        )?;
        let mosaic = source.source();
        self.built.insert(scene_id, source);
        Ok(mosaic)
    }

    fn retire_completed(&mut self, _completed: SubmissionSerial) {}

    fn release_all_imports_gpu_idle(&mut self) {
        self.built.clear();
    }

    fn imports_alive(&self) -> usize {
        self.built.len()
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

pub fn bench_config() -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

/// Стенд записи: бэкенд, поток кадров, подставной кодер и пробуждения потока по событиям сценария.
pub struct SummaryStand {
    pub backend: VulkanDisplayBackend,
    stream: RawFrameStream,
    epoch: StreamEpoch,
    returned: Arc<Returned>,
    pub encoder_log: Arc<Mutex<EncoderLog>>,
    next_wake: u64,
    delivered: usize,
}

impl SummaryStand {
    /// Бэкенд с журналом `journal`, взведённый видеопуть и подключённый подставной кодер. `None` — GPU пропущен.
    pub fn start(journal: JournalSink, scenes: Vec<Scene>, pick: ScenePick) -> Option<Self> {
        Self::start_with_geometry(journal, scenes, pick, Geometry::DEFAULT)
    }

    /// То же с заданными размерами сенсора и выхода цепочки.
    pub fn start_with_geometry(
        journal: JournalSink,
        scenes: Vec<Scene>,
        pick: ScenePick,
        geometry: Geometry,
    ) -> Option<Self> {
        Self::start_configured(journal, scenes, pick, geometry, bench_config())
    }

    /// То же с заданной конфигурацией потока рендера (например, шумодав видоискателя выключен).
    pub fn start_configured(
        journal: JournalSink,
        scenes: Vec<Scene>,
        pick: ScenePick,
        geometry: Geometry,
        render_config: RenderLoopConfig,
    ) -> Option<Self> {
        Self::start_with_white(
            journal,
            scenes,
            pick,
            geometry,
            render_config,
            held_white(MANUAL_KELVIN),
        )
    }

    /// То же со связкой владельца белой, которой управляет тест (указания белой публикуются посреди прогона).
    pub fn start_with_white(
        journal: JournalSink,
        scenes: Vec<Scene>,
        pick: ScenePick,
        geometry: Geometry,
        render_config: RenderLoopConfig,
        white: render_loop::viewfinder::WhiteLinks,
    ) -> Option<Self> {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_queue_demand: raw_frame_stream::VideoQueueDemand::VideoDepth,
            ..RawFrameStreamConfig::default()
        });
        let backend = headless_camera_backend_with_white_or_skip(
            &render_config,
            stream.viewfinder(),
            Box::new(move |context| {
                Ok(Box::new(SceneImporter {
                    context: context.clone(),
                    sensor: geometry.sensor,
                    scenes: scenes.clone(),
                    pick,
                    built: HashMap::new(),
                    counters: ImportCacheCounters::default(),
                }))
            }),
            white,
        )?;
        // Приёмник журнала подключается ДО присоединения surface.
        let mut backend = backend.with_journal(journal);
        let surface_log = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&surface_log, 1), super::viewfinder_rig::SURFACE_SIZE)
            .expect("surface присоединяется");
        let mut passport = stream_passport();
        passport.buffer_size = geometry.sensor;
        passport.valid_area = PixelRect {
            left: 0,
            top: 0,
            size: geometry.sensor,
        };
        passport.sensor_area = camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(geometry.sensor);
        let epoch = stream.producer().begin_stream(Arc::new(passport)).epoch;
        let (sink, encoder_log) = RecordingSink::new(&backend.context().clone(), geometry.extent, Vec::new());
        arm_and_attach_sink(
            &mut backend,
            arm_spec(
                geometry.extent,
                VideoProbeColorMode::Sdr8,
                VideoFps::Fps60,
                VideoProbeChainMode::UnifiedVideoIsp,
            ),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(0)),
        );
        Some(Self {
            backend,
            stream,
            epoch,
            returned: Arc::new(Returned::default()),
            encoder_log,
            next_wake: 0,
            delivered: 0,
        })
    }

    /// Камера присылает следующий кадр, поток разбирает очередь до конца. Возвращает номер кадра (с нуля).
    pub fn deliver_next_frame(&mut self) -> usize {
        let index = self.delivered;
        offer(
            &self.stream,
            self.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &self.returned,
        );
        self.delivered += 1;
        self.wake();
        let Self {
            backend,
            stream,
            next_wake,
            ..
        } = self;
        wake_until_viewfinder_queue_is_empty(stream, || {
            backend.render_with_video_steps(timing(*next_wake));
            *next_wake += 1;
        });
        index
    }

    /// Камера присылает кадр БЕЗ результата съёмки (пара не придёт: поток отдаёт кадр без метаданных после ожидания).
    /// Разбор очереди — как у [`Self::deliver_next_frame`]. Возвращает номер кадра.
    pub fn deliver_next_frame_without_metadata(&mut self) -> usize {
        let index = self.delivered;
        let sensor_ts = frame_timestamp(index);
        self.stream.producer().offer_frame(
            self.epoch,
            raw_frame_stream::OfferedFrame {
                sensor_timestamp: camera_contract::capture_result::SensorTimestamp::from_nanos(sensor_ts),
                acquire_fence: gpu_vulkan::sync::GpuWaitFence::already_signaled(),
                frame: Box::new(super::viewfinder_rig::FakeFrame::new(
                    sensor_ts,
                    Arc::clone(&self.returned),
                )),
            },
            std::time::Instant::now(),
        );
        self.delivered += 1;
        self.wake();
        self.wake_until_idle();
        index
    }

    /// Доставляет `count` кадров подряд.
    pub fn deliver_frames(&mut self, count: usize) {
        for _ in 0..count {
            self.deliver_next_frame();
        }
    }

    /// Доставляет `count` кадров, НЕ разбирая очередь до конца (всплеск: поток успевает не за каждый кадр).
    pub fn deliver_burst(&mut self, count: usize) {
        for _ in 0..count {
            let index = self.delivered;
            offer(
                &self.stream,
                self.epoch,
                frame_timestamp(index),
                i64::try_from(index).expect("индекс") + 1,
                &self.returned,
            );
            self.delivered += 1;
            self.wake();
        }
    }

    /// Одно пробуждение потока: шаги видео и кадр показа.
    pub fn wake(&mut self) {
        self.backend.render_with_video_steps(timing(self.next_wake));
        self.next_wake += 1;
    }

    /// Пробуждения до пустой очереди камеры.
    pub fn wake_until_idle(&mut self) {
        let Self {
            backend,
            stream,
            next_wake,
            ..
        } = self;
        wake_until_viewfinder_queue_is_empty(stream, || {
            backend.render_with_video_steps(timing(*next_wake));
            *next_wake += 1;
        });
    }

    /// Дописывает запись, снимает взвод (после снятия собраны все слоты) и освобождает стенд.
    pub fn finish(mut self) {
        self.wake_until_idle();
        flush_encoder_presents(&mut self.backend, frame_timestamp(self.delivered));
        stop_and_disarm(
            &mut self.backend,
            RecordBoundary::from_nanos(frame_timestamp(self.delivered.saturating_sub(1))),
        );
        self.stream.producer().end_stream(self.epoch);
        assert!(self.backend.detach().is_some(), "окно возвращено");
        assert_no_validation_errors(self.backend.context());
    }
}

/// Сводка в виде удобном тесту: ключи кадра, сетка, геометрия и числа по полям.
pub struct Summary {
    pub seq: u64,
    pub sensor_ns: i64,
    pub columns: u64,
    pub rows: u64,
    pub extent: [u64; 2],
    pub group: [u64; 2],
    pub record: Value,
}

impl Summary {
    pub fn of(record: &Value) -> Self {
        let pair = |name: &str| {
            let values = record[name]
                .as_array()
                .unwrap_or_else(|| panic!("`{name}` не массив в {record}"));
            [values[0].as_u64().expect("число"), values[1].as_u64().expect("число")]
        };
        let grid = pair("grid");
        Self {
            seq: unsigned(record, "seq"),
            sensor_ns: JournalFile::int(record, "sensor_ns"),
            columns: grid[0],
            rows: grid[1],
            extent: pair("extent"),
            group: pair("group"),
            record: record.clone(),
        }
    }

    /// Числа поля по зонам (`зона = строка * колонок + колонка`).
    pub fn field(&self, name: &str) -> Vec<u64> {
        self.record["zones"][name]
            .as_array()
            .unwrap_or_else(|| panic!("в сводке нет поля `{name}`: {}", self.record))
            .iter()
            .map(|value| value.as_u64().expect("число зоны"))
            .collect()
    }

    /// Прямоугольник зоны в пикселях выхода `[x0, y0, x1, y1)`: столбцы групп `[ceil(c*G/C), ceil((c+1)*G/C))` ×
    /// размер группы, обрезанные размером выхода (формула механизма сводки, её же повторяет инструмент на ПК).
    pub fn zone_rect(&self, column: u64, row: u64) -> [u64; 4] {
        let groups = [
            self.extent[0].div_ceil(self.group[0]),
            self.extent[1].div_ceil(self.group[1]),
        ];
        let span = |index: u64, count: u64, groups: u64, group: u64, extent: u64| {
            let start = (index * groups).div_ceil(count) * group;
            let end = (((index + 1) * groups).div_ceil(count) * group).min(extent);
            (start.min(extent), end)
        };
        let (x0, x1) = span(column, self.columns, groups[0], self.group[0], self.extent[0]);
        let (y0, y1) = span(row, self.rows, groups[1], self.group[1], self.extent[1]);
        [x0, y0, x1, y1]
    }

    pub fn zone_pixels(&self, column: u64, row: u64) -> u64 {
        let rect = self.zone_rect(column, row);
        (rect[2] - rect[0]) * (rect[3] - rect[1])
    }
}

/// Записи `shader_summary` стадии `stage` в порядке файла.
pub fn summaries_of_stage(file: &JournalFile, stage: &str) -> Vec<Summary> {
    file.of_kind("shader_summary")
        .into_iter()
        .filter(|record| record["stage"] == stage)
        .map(Summary::of)
        .collect()
}

/// Неотрицательное целое поле записи; иное — провал теста с понятным сообщением.
pub fn unsigned(record: &Value, field: &str) -> u64 {
    record[field]
        .as_u64()
        .unwrap_or_else(|| panic!("поле `{field}` не неотрицательное целое в {record}"))
}
