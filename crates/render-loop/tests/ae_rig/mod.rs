//! Стенд AE на настоящем драйвере: камера + движок + сцена с яркостью, зависящей от экспозиции кадра
//! (используется `vulkan_ae_scene.rs`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "стенд тестов: падение — сигнал о провале"
)]

pub mod cpu_reference;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::awb_support::{
    FRAME_SIZE, FakeFrame, Returned, fixture_tiles, mosaic_from_tiles, stream_passport,
    stream_passport_without_cold_edge_neutral,
};
use super::support::{Journal, fake_surface};
use super::vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};
use super::white_engine::WhiteTestEngine;
use camera_contract::auto_exposure::{
    AppliedExposure, ExposureAuthority, ExposureDirective, ExposureProduct, ExposureProposalChannel,
};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::frame_passport::{CaptureColorHints, FrameCaptureDetails};
use camera_contract::three_a::{
    AeAfLock, DirectiveGeneration, DirectiveSlot, MeteringRegion, PointOfInterest, PointRequestId, RequestOrigin,
    ThreeAProfile, ThreeAResultState,
};
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::sync::GpuWaitFence;
use isp_model::tone::{ToneCurve, ToneCurveSettings};
use isp_model::transfer::srgb_decode;
use raw_frame_stream::{OfferedFrame, RawFrameLease, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::{DisplayBackend, FrameTiming, PresentTarget};
use render_loop::config::{AutoExposureConfig, DisplayColorConfig, RenderLoopConfig, ViewfinderConfig};
use render_loop::viewfinder::{AutoExposureLinks, ViewfinderDiagnostics, WhiteLinks};
use render_loop::vulkan_backend::{
    CameraFrameImporter, CameraImportError, SubmissionSerial, ViewfinderReadback, VulkanDisplayBackend,
};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::surface::SurfaceSize;
use shell_contract::time_source::fake::ManualTimeSource;

pub const SURFACE_SIZE: SurfaceSize = SurfaceSize {
    width_px: 96,
    height_px: 160,
};
pub const FIRST_TS: i64 = 1_000_000_000;
pub const FRAME_NANOS: i64 = 16_666_667;
pub const BRACKET_TS_BASE: i64 = 9_000_000_000;
/// «Сейчас» рендера на старте стенда: час после загрузки, то есть заметно позже всех меток кадров и сроков показа.
const STAND_START_NANOS: i64 = 3_600_000_000_000;
/// Через сколько кадров новая экспозиция запроса видна на кадрах (задержка конвейера сенсора: 7–8 кадров).
pub const SENSOR_DELAY_FRAMES: i64 = 8;
/// Белая плитка ColorChecker в кадре лампы 2800 К: её центр в фикстуре.
pub const WHITE_TILE: usize = 20 * 32 + 2;
/// ISO кадров стенда; меняется только выдержка.
pub const ISO: u32 = 100;
/// Плиток статистики в кадре стенда (32×24: одна ячейка 2×2 на плитку).
pub const TILE_COUNT: usize = 32 * 24;
/// Масштаб сцены: подобран так, что цель замера ≈ 1 с·ISO (проверяется тестом `the_scene_is_calibrated...`).
pub const SCENE_SCALE: f64 = 0.0748;
/// Старт на 2 EV темнее цели.
pub const DARK_START_PRODUCT: f64 = 0.25;

pub fn timing(frame_index: u64) -> FrameTiming {
    let expected_present = MonotonicNanos::from_nanos(1_000_000 * i64::try_from(frame_index).expect("кадр"));
    FrameTiming {
        frame_index,
        vsync_sequence: frame_index + 1,
        skipped_vsyncs: 0,
        target: PresentTarget::latch_immediately(expected_present, expected_present),
    }
}

// ---- импортёр, мозаики которого тест создаёт по ходу (яркость зависит от экспозиции кадра) ----

pub type SharedScenes = Arc<Mutex<HashMap<i64, Arc<Vec<u16>>>>>;

pub struct LiveSceneImporter {
    context: gpu_vulkan::context::GpuContext,
    scenes: SharedScenes,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl CameraFrameImporter for LiveSceneImporter {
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
        let texels = self
            .scenes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&sensor_ts)
            .cloned()
            .ok_or_else(|| CameraImportError::Platform(format!("неизвестный кадр {sensor_ts}")))?;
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

// ---- стенд: камера + движок + сцена ----

/// Что видно на экране после кадра.
#[derive(Debug, Clone, Copy)]
pub struct Shot {
    pub frame: i64,
    /// «Выдержка × ISO», стоявшая на кадре.
    pub sensor_product: f64,
    /// Яркость плашки на экране, линейный свет (`None` — кадр не показан).
    pub display_luminance: Option<f64>,
    /// Закодированный пиксель плашки (`None` — кадр не показан).
    pub pixel: Option<[f32; 3]>,
}

pub struct AeRig {
    pub backend: VulkanDisplayBackend,
    pub stream: RawFrameStream,
    pub epoch: StreamEpoch,
    pub returned: Arc<Returned>,
    pub scenes: SharedScenes,
    pub directives: DirectiveSlot<ExposureDirective>,
    pub proposals: ExposureProposalChannel,
    /// Цвет белой плитки лампы, нормированный по наибольшему каналу.
    pub tile: [f64; 3],
    /// Масштаб сцены и разрешение пересвета (см. `RigSetup`).
    pub scene_scale: f64,
    pub allow_clipping: bool,
    /// Распределение яркости по плиткам.
    pub layout: SceneLayout,
    /// Освещённость сцены относительно исходной (1 — исходная).
    pub light: f64,
    /// Что реально стоит на кадрах сейчас.
    pub sensor_product: f64,
    /// Метка экспозиции запроса, чьи кадры идут сейчас (14q): её вернёт результат кадра.
    pub sensor_stamp: ExposureStamp,
    /// Что стоит в запросе камеры (видно на кадрах через задержку).
    pub commanded_product: f64,
    /// Метка запроса камеры: с какой компенсацией посчитан `commanded_product`.
    pub commanded_stamp: ExposureStamp,
    /// Компенсация EV движка: запрос = предложение рендера × 2^компенсация (как `RawStatsExposure`).
    pub bias: ExposureBias,
    /// Последнее предложение рендера (для EV 0): по нему движок пересобирает запрос при смене компенсации.
    pub last_proposal_target: Option<f64>,
    /// Запросы в пути к кадрам: (кадр, с которого видно, произведение, метка).
    pub pending: VecDeque<(i64, f64, ExposureStamp)>,
    pub seen: Option<DirectiveGeneration>,
    pub lock: AeAfLock,
    /// Куда указание движка велит мерить: весь кадр или точка тапа.
    pub metering: PointOfInterest,
    pub frame: i64,
    pub render_index: u64,
    /// Часы рендера: идут на период кадра за тик, а не по настоящему времени. Политика шумодава держит паузы по часам,
    /// и на загруженной машине настоящее время переключало её на другом кадре — картинка прогонов расходилась.
    pub time: Arc<ManualTimeSource>,
    pub sequence: i64,
    pub history: Vec<Shot>,
    /// Кадр, на котором камера впервые увидела предложение (и опубликовала `applied`).
    pub first_applied_at: Option<i64>,
    /// «Движок белого» теста (роль владельца белого); `None` — белая задана стендом заранее.
    pub white_engine: Option<WhiteTestEngine>,
    /// Подсказки цвета результата по номеру кадра стенда; `None` — подсказок нет.
    pub hints_by_frame: Option<Box<dyn Fn(i64) -> CaptureColorHints>>,
}

/// Белая точка лампы 2800 К задана вручную: AWB не прячет тёмные первые кадры и не гуляет вместе с экспозицией,
/// поэтому в тесте меняется только экспозиция.
pub fn manual_lamp_white() -> WhiteLinks {
    held_white(2800.0)
}

/// Чем отличаются сценарии стенда.
pub struct RigSetup {
    /// Настройки AE (`None` — ящики AE не переданы).
    pub auto_exposure: Option<AutoExposureConfig>,
    /// Указания AWB (`None` — AWB автоматический, как в продукте).
    pub white_balance: Option<WhiteLinks>,
    /// Сцена фикстуры, чья белая плитка заливает кадр.
    pub scene: &'static str,
    /// Экспозиция первых кадров, с·ISO.
    pub start_product: f64,
    /// Масштаб сцены (яркость кадра = масштаб × свет × экспозиция).
    pub scene_scale: f64,
    /// Разрешено ли пересвечивать кадры (значения обрезаются белым сенсора).
    pub allow_clipping: bool,
    /// Как яркость распределена по плиткам кадра.
    pub layout: SceneLayout,
    /// Какой поток камеры видит стенд.
    pub stream: RigStream,
}

/// Поток камеры стенда AE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RigStream {
    /// Обычный поток: калибровка цвета даёт нейтраль камеры по всей таблице Робертсона.
    Reference,
    /// Калибровка даёт параметры ISP, но нейтрали камеры для холодного края таблицы (12000 К) нет: цвет потока
    /// «негодный» для источников белого, а расписание статистики и замер AE от цвета не зависят.
    WithoutColdEdgeNeutral,
}

/// Распределение яркости сцены по плиткам статистики (сетка 32×24 = кадр стенда).
#[derive(Debug, Clone, PartialEq)]
pub enum SceneLayout {
    /// Вся сцена одной яркости (серая плашка на весь кадр).
    Uniform,
    /// Своя относительная отражательная способность у каждой плитки (строки сверху вниз, 768 чисел).
    PerTile(Vec<f64>),
}

impl SceneLayout {
    /// Относительная яркость плитки `index` (1 — как у ровной сцены).
    pub fn reflectance(&self, index: usize) -> f64 {
        match self {
            Self::Uniform => 1.0,
            Self::PerTile(tiles) => tiles[index],
        }
    }
}

pub fn rig_or_skip(auto_exposure: Option<AutoExposureConfig>) -> Option<(AeRig, Arc<Journal>)> {
    rig_with(RigSetup {
        auto_exposure,
        white_balance: Some(manual_lamp_white()),
        scene: "checker_bb2800",
        start_product: DARK_START_PRODUCT,
        scene_scale: SCENE_SCALE,
        allow_clipping: false,
        layout: SceneLayout::Uniform,
        stream: RigStream::Reference,
    })
}

pub fn rig_with(setup: RigSetup) -> Option<(AeRig, Arc<Journal>)> {
    rig_with_links(setup, None)
}

/// То же, но ящики AE (указания и предложения) заданы снаружи: владельцем указаний выступает НАСТОЯЩИЙ движок
/// камеры (сквозные тесты), а не помощник стенда. `None` — стенд заводит свои ящики, как раньше.
pub fn rig_with_links(setup: RigSetup, shared_links: Option<AutoExposureLinks>) -> Option<(AeRig, Arc<Journal>)> {
    rig_with_links_journaled(setup, shared_links, None)
}

/// То же, плюс приёмник журнала «чёрного ящика» (подключается ДО присоединения surface, как в продукте).
pub fn rig_journaled(setup: RigSetup, journal_sink: frame_journal::JournalSink) -> Option<(AeRig, Arc<Journal>)> {
    rig_with_links_journaled(setup, None, Some(journal_sink))
}

/// Ящики AE и приёмник журнала заданы снаружи сразу: сквозные стенды «настоящий движок + журнал» (fasticamera-app).
pub fn rig_with_links_journaled(
    setup: RigSetup,
    shared_links: Option<AutoExposureLinks>,
    journal_sink: Option<frame_journal::JournalSink>,
) -> Option<(AeRig, Arc<Journal>)> {
    let RigSetup {
        auto_exposure,
        white_balance,
        scene,
        start_product,
        scene_scale,
        allow_clipping,
        layout,
        stream: rig_stream,
    } = setup;
    let enabled = auto_exposure.is_some();
    let render_config = RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        viewfinder: ViewfinderConfig {
            auto_exposure: auto_exposure.unwrap_or_default(),
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    };
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        ..RawFrameStreamConfig::default()
    });
    let scenes: SharedScenes = Arc::default();
    let importer_scenes = Arc::clone(&scenes);
    let backend = headless_camera_backend_with_white_or_skip(
        &render_config,
        stream.viewfinder(),
        Box::new(move |context| {
            Ok(Box::new(LiveSceneImporter {
                context: context.clone(),
                scenes: Arc::clone(&importer_scenes),
                entries: HashMap::new(),
                counters: ImportCacheCounters::default(),
            }))
        }),
        white_balance.unwrap_or_default(),
    )?;
    let (directives, proposals) = match shared_links {
        Some(links) => (links.directives, links.proposals),
        None => (DirectiveSlot::new(), ExposureProposalChannel::new()),
    };
    let backend = if enabled {
        backend.with_auto_exposure(AutoExposureLinks {
            directives: directives.clone(),
            proposals: proposals.clone(),
        })
    } else {
        backend
    };
    let journal = Arc::new(Journal::default());
    let mut backend = match journal_sink {
        Some(sink) => backend.with_journal(sink),
        None => backend,
    };
    let time = ManualTimeSource::starting_at(
        MonotonicNanos::from_nanos(STAND_START_NANOS),
        BoottimeNanos::from_nanos(STAND_START_NANOS),
    );
    backend.attach_time(Arc::clone(&time) as _);
    backend
        .attach(fake_surface(&journal, 1), SURFACE_SIZE)
        .expect("surface присоединяется");
    let passport = match rig_stream {
        RigStream::Reference => stream_passport(),
        RigStream::WithoutColdEdgeNeutral => stream_passport_without_cold_edge_neutral(),
    };
    let epoch = stream.producer().begin_stream(Arc::new(passport)).epoch;
    let tile = fixture_tiles(scene)[WHITE_TILE];
    let brightest = tile.into_iter().fold(f64::MIN, f64::max);
    Some((
        AeRig {
            backend,
            stream,
            epoch,
            returned: Arc::new(Returned::default()),
            scenes,
            directives,
            proposals,
            tile: tile.map(|channel| channel / brightest),
            light: 1.0,
            sensor_product: start_product,
            sensor_stamp: ExposureStamp::FromTarget {
                compensation: ExposureBias::NONE,
            },
            commanded_product: start_product,
            commanded_stamp: ExposureStamp::FromTarget {
                compensation: ExposureBias::NONE,
            },
            bias: ExposureBias::NONE,
            last_proposal_target: None,
            scene_scale,
            allow_clipping,
            layout,
            pending: VecDeque::new(),
            seen: None,
            lock: AeAfLock::Unlocked,
            metering: PointOfInterest::WholeFrame,
            frame: 0,
            render_index: 0,
            time,
            sequence: 1,
            history: Vec::new(),
            first_applied_at: None,
            white_engine: None,
            hints_by_frame: None,
        },
        journal,
    ))
}

impl AeRig {
    pub fn timestamp(&self) -> i64 {
        FIRST_TS + self.frame * FRAME_NANOS
    }

    /// Плитки сцены (камерные доли белого до баланса): яркость пропорциональна экспозиции кадра, освещённости и
    /// отражению плитки, цвет — белая плитка лампы. Чистая функция полей стенда: по ней же тест строит эталон CPU.
    pub fn scene_tiles(&self, sensor_product: f64) -> Vec<[f64; 3]> {
        let level = self.scene_scale * self.light * sensor_product;
        (0..TILE_COUNT)
            .map(|index| {
                let rgb = self
                    .tile
                    .map(|channel| channel * level * self.layout.reflectance(index));
                if self.allow_clipping {
                    // Белый сенсора: пересвеченный канал не бывает ярче 1.
                    rgb.map(|channel| channel.min(1.0))
                } else {
                    assert!(
                        rgb.iter().all(|channel| *channel < 0.9),
                        "сцена не должна пересвечиваться в тесте: плитка {index} {rgb:?}"
                    );
                    rgb
                }
            })
            .collect()
    }

    /// Мозаика сцены кадра `sensor_ts` (см. [`Self::scene_tiles`]).
    pub fn insert_scene(&self, sensor_ts: i64, sensor_product: f64) {
        let tiles = self.scene_tiles(sensor_product);
        self.scenes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(sensor_ts, Arc::new(mosaic_from_tiles(&tiles)));
    }

    pub fn offer(&mut self, sensor_ts: i64, result: Option<FrameCaptureDetails>) {
        let producer = self.stream.producer();
        let now = Instant::now();
        producer.offer_frame(
            self.epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(sensor_ts),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(FakeFrame {
                    sensor_ts,
                    storage: Box::new(0),
                    returned: Arc::clone(&self.returned),
                }),
            },
            now,
        );
        if let Some(details) = result {
            producer.offer_capture_result(self.epoch, details, now);
        }
    }

    pub fn result_with(&mut self, sensor_ts: i64, sensor_product: f64, origin: RequestOrigin) -> FrameCaptureDetails {
        self.result_with_flash(
            sensor_ts,
            sensor_product,
            origin,
            camera_contract::flash::FlashResult::UNREPORTED,
        )
    }

    /// Результат кадра с тем, что HAL сообщил о вспышке.
    pub fn result_with_flash(
        &mut self,
        sensor_ts: i64,
        sensor_product: f64,
        origin: RequestOrigin,
        flash: camera_contract::flash::FlashResult,
    ) -> FrameCaptureDetails {
        self.sequence += 1;
        FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(self.sequence),
                sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
                exposure_time: Some(Duration::from_secs_f64(sensor_product / f64::from(ISO))),
                sensitivity_iso: Some(ISO),
                reported_frame_duration: None,
                rolling_shutter_skew: None,
                three_a: ThreeAResultState {
                    flash,
                    // Как настоящий бэкенд: метка запроса, чьи кадры идут сейчас (14q).
                    exposure_stamp: FrameExposureStamp::echoed(self.sensor_stamp),
                    ..ThreeAResultState::unreported(origin)
                },
            },
            color: self
                .hints_by_frame
                .as_ref()
                .map_or_else(CaptureColorHints::default, |hints| hints(self.frame)),
        }
    }

    pub fn presented(&mut self) -> u64 {
        self.backend
            .diagnostics()
            .camera
            .map_or(0, |camera| camera.camera_frames_presented)
    }

    pub fn render(&mut self) -> bool {
        let before = self.presented();
        assert_presented_or_skipped(self.backend.render_and_present(timing(self.render_index)));
        self.render_index += 1;
        self.time.advance(Duration::from_nanos(FRAME_NANOS.unsigned_abs()));
        self.presented() > before
    }

    /// Яркость плашки на экране (линейный свет экрана, sRGB-основные).
    pub fn display_luminance(&self) -> f64 {
        let [red, green, blue] = self.display_pixel().map(|channel| f64::from(srgb_decode(channel)));
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    }

    /// Закодированный пиксель центра изображения видоискателя.
    pub fn display_pixel(&self) -> [f32; 3] {
        let image: ViewfinderReadback = self
            .backend
            .read_viewfinder_image()
            .expect("readback изображения видоискателя")
            .expect("изображение видоискателя есть");
        let pixel = image.pixels[(image.height as usize / 2) * image.width as usize + image.width as usize / 2];
        [pixel[0], pixel[1], pixel[2]]
    }

    /// Движок камеры: замечает новое предложение, ставит его в запрос и публикует указание с `applied`.
    pub fn engine_reacts(&mut self) {
        if let Some(white) = self.white_engine.as_mut() {
            white.react();
        }
        let Some((generation, proposal)) = self.proposals.newer_than(self.seen) else {
            return;
        };
        self.seen = Some(generation);
        self.last_proposal_target = Some(proposal.target.seconds_iso());
        self.command_from_last_proposal();
        self.first_applied_at.get_or_insert(self.frame);
    }

    /// Движок пересобирает запрос: предложение × 2^компенсация, метка — та же компенсация; кадры увидят запрос
    /// через `SENSOR_DELAY_FRAMES`, указание рендеру — сразу.
    fn command_from_last_proposal(&mut self) {
        let Some(target) = self.last_proposal_target else {
            return;
        };
        self.commanded_product = target * f64::from(self.bias.ev()).exp2();
        self.commanded_stamp = ExposureStamp::FromTarget {
            compensation: self.bias,
        };
        self.pending.push_back((
            self.frame + SENSOR_DELAY_FRAMES,
            self.commanded_product,
            self.commanded_stamp,
        ));
        self.publish_directive();
    }

    /// Человек сдвинул шкалу Exposure: движок сразу пересобирает запрос по последнему предложению.
    pub fn set_exposure_bias(&mut self, bias: ExposureBias) {
        self.bias = bias;
        self.command_from_last_proposal();
    }

    /// Движок камеры объявил предвспышку снимка `shot`: рендер обязан мерить каждый кадр.
    pub fn publish_active_preflash(&self, shot: u64) {
        self.directives.publish(ExposureDirective {
            flash: camera_contract::flash::FlashDirective {
                preflash: camera_contract::flash::PreflashMetering::Active {
                    shot: camera_contract::flash::FlashShotId(shot),
                },
                planned: None,
            },
            ..ExposureDirective::DEFAULT
        });
    }

    pub fn publish_directive(&self) {
        self.directives.publish(ExposureDirective {
            metering: self.metering,
            lock: self.lock,
            profile: ThreeAProfile::Photo,
            authority: ExposureAuthority::Automatic,
            bias: self.bias,
            applied: ExposureProduct::from_seconds_iso(self.commanded_product)
                .ok()
                .map(|product| AppliedExposure {
                    product,
                    shortfall_ev: 0.0,
                    reach: camera_contract::auto_exposure::ProductReach::Unbounded,
                }),
            stream_start: None,
            flash: camera_contract::flash::FlashDirective::INACTIVE,
            ..ExposureDirective::DEFAULT
        });
    }

    /// Тап: движок велит мерить и фокусироваться по региону (номер тапа `request`).
    pub fn tap(&mut self, region: MeteringRegion, request: PointRequestId) {
        self.metering = PointOfInterest::Point { region, request };
        self.publish_directive();
    }

    pub fn set_lock(&mut self, lock: AeAfLock) {
        self.lock = lock;
        self.publish_directive();
    }

    /// Экспозиция, дошедшая до кадров к текущему кадру (запрос камеры виден с задержкой конвейера).
    pub fn apply_due_exposure(&mut self) {
        while let Some(&(due, product, stamp)) = self.pending.front() {
            if due > self.frame {
                break;
            }
            self.sensor_product = product;
            self.sensor_stamp = stamp;
            self.pending.pop_front();
        }
    }

    /// Кадр камеры: экспозиция по задержке, сцена, показ, реакция движка.
    pub fn step(&mut self) -> Shot {
        self.step_with(true)
    }

    /// То же, но результат запроса кадра можно не присылать (`paired = false`): пара не придёт никогда.
    pub fn step_with(&mut self, paired: bool) -> Shot {
        self.apply_due_exposure();
        let sensor_ts = self.timestamp();
        self.insert_scene(sensor_ts, self.sensor_product);
        let result = paired.then(|| self.result_with(sensor_ts, self.sensor_product, RequestOrigin::Repeating));
        self.offer(sensor_ts, result);
        if !paired {
            self.stream
                .producer()
                .expire_pending(Instant::now() + Duration::from_secs(1));
        }
        let shown = self.render();
        let shot = Shot {
            frame: self.frame,
            sensor_product: self.sensor_product,
            display_luminance: shown.then(|| self.display_luminance()),
            pixel: shown.then(|| self.display_pixel()),
        };
        self.history.push(shot);
        self.engine_reacts();
        self.frame += 1;
        shot
    }

    pub fn run(&mut self, frames: usize) {
        for _ in 0..frames {
            self.step();
        }
    }

    pub fn viewfinder(&mut self) -> ViewfinderDiagnostics {
        self.backend.diagnostics().viewfinder.expect("диагностика видоискателя")
    }

    pub fn last_luminance(&self) -> f64 {
        self.history
            .iter()
            .rev()
            .find_map(|shot| shot.display_luminance)
            .expect("был показанный кадр")
    }

    pub fn finish(mut self, journal: &Arc<Journal>) {
        let _ = journal;
        self.stream.producer().end_stream(self.epoch);
        assert_presented_or_skipped(self.backend.render_and_present(timing(self.render_index)));
        assert!(self.backend.detach().is_some(), "окно возвращено");
        let counters = self.stream.counters();
        assert_eq!(counters.leaked_leases, 0, "{counters:?}");
        assert_eq!(counters.frames_outstanding, 0, "{counters:?}");
        assert_no_validation_errors(self.backend.context());
    }
}

/// Экранный средний серый: куда тон ставит `scene_middle_gray`.
pub fn display_middle_gray() -> f64 {
    let settings = ToneCurveSettings::default();
    f64::from(settings.display_middle_gray)
}

/// Что тон даёт на экране для яркости сцены `scene_luminance`.
pub fn tone_display(scene_luminance: f32) -> f64 {
    let curve = ToneCurve::resolve(&ToneCurveSettings::default()).expect("тон");
    f64::from(curve.map_channel(scene_luminance))
}

pub fn ev_error(luminance: f64, wanted: f64) -> f64 {
    (luminance / wanted).log2()
}

pub fn converged_rig() -> Option<(AeRig, Arc<Journal>)> {
    let (mut rig, journal) = rig_or_skip(Some(AutoExposureConfig::default()))?;
    rig.run(80);
    Some((rig, journal))
}
