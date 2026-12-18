//! Общий стенд сквозных GPU-тестов продуктового шумодава живого видоискателя (`vulkan_viewfinder_denoise*.rs`).
//!
//! Поднимает настоящий `VulkanDisplayBackend::new_headless_camera_preview` на RADV с полной validation,
//! поддельным источником 400 Гц гироскопа (`FakeMotionSource`), таблицей шума `DeviceNoiseTable`, профилем
//! движения `DeviceMotionProfile`, пресетом `DenoisePreset::default()` и генератором текстурных + зашумлённых
//! кадров RAW16 (плюс движущийся объект, мишень полос и тёмная полоса около чёрного).

#![allow(
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "в тестах падение и есть сигнал о провале; разные тесты берут своё подмножество"
)]

pub mod scene;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camera_contract::auto_exposure::ExposureProposalChannel;
use camera_contract::capabilities::SensorLevels;
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{FrameCaptureDetails, StreamPassport};
use camera_contract::geometry::{PixelRect, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::DirectiveSlot;
use camera_motion::{
    CameraMotionEntry, DeviceMotionProfile, MOTION_PROFILE_SCHEMA, OpticalStabilization, ProfileFacing,
};
use denoise_model::DenoisePresetBank;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::sync::GpuWaitFence;
use noise_model::{CameraNoiseCurve, ChannelNoise, DeviceIdentity, DeviceNoiseTable, IsoPoint, TableProvenance};
use raw_frame_stream::{OfferedFrame, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend;
use render_loop::config::{
    DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, ViewfinderDenoiseAlignment, ViewfinderDenoiseConfig,
    ViewfinderDenoiseMode,
};
use render_loop::viewfinder::{
    AutoExposureLinks, AwbStatisticsReader, ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderDiagnostics,
    ViewfinderPreviewScale,
};
use render_loop::vulkan_backend::{ViewfinderDenoiseRuntime, ViewfinderReadback, VulkanDisplayBackend};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravitySlot, GravitySubscription, GravityVector};
use shell_contract::motion::{
    AngularVelocity, GyroRequest, GyroSample, GyroSubscription, MotionRing, MotionSource, OrientationSubscription,
    SensorSourceError,
};

#[allow(
    unused_imports,
    reason = "часть тестов использует метрики из scene напрямую или через mod"
)]
pub use scene::{
    BLACK_LEVEL, FRAME_SIZE, FrameSpec, PatchStats, PatternedImporter, READ_COEFF, SHOT_COEFF, SURFACE_SIZE,
    WHITE_LEVEL, generate_raw_frame, measure_patch_normalized, rms_luma_diff,
};

use super::support::{Journal, fake_surface};
use super::viewfinder_rig::{FakeFrame, Returned, calibration, capture_hints, present_until_processed, timing};
use super::vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

pub const FRAME_STEP_NANOS: i64 = 16_666_667;
pub const BASE_TS_NANOS: i64 = 1_000_000_000;

/// Как сформировать захват очередного кадра.
#[derive(Debug, Clone, Copy)]
pub struct OfferOptions {
    pub spec: FrameSpec,
    pub exposure_ms: u64,
    pub sensitivity_iso: Option<u32>,
    pub with_paired_meta: bool,
}

impl Default for OfferOptions {
    fn default() -> Self {
        Self {
            spec: FrameSpec::default(),
            exposure_ms: 10,
            sensitivity_iso: Some(100),
            with_paired_meta: true,
        }
    }
}

/// Сценарий движения для [`FakeMotionSource`]: что «чувствует» телефон в каждый момент (стенды стабилизации задают
/// известный поворот, дыры датчика и наклон телефона). Без сценария источник отдаёт нулевую скорость.
pub trait MotionScript: Send + Sync {
    /// Угловая скорость гироскопа (оси устройства Android) в момент `time_ns`; `None` — отсчёта нет (дыра датчика).
    fn velocity_at(&self, time_ns: i64) -> Option<AngularVelocity>;

    /// Вектор гравитации телефона в момент `time_ns`; `None` — сценарий гравитацию не задаёт (датчика «нет»).
    fn gravity_at(&self, time_ns: i64) -> Option<GravityVector>;
}

/// Поддельный источник гироскопа: 400 Гц угловые скорости в реальном `MotionRing` (нулевые, пока не задан сценарий
/// [`MotionScript`]), счётчик живых подписок.
pub struct FakeMotionSource {
    ring: Arc<MotionRing>,
    gyro_available: AtomicBool,
    active_subscriptions: Arc<AtomicUsize>,
    last_pushed_ns: Mutex<Option<i64>>,
    /// Сценарий движения; `None` — нули и без гравитации (прежнее поведение стендов).
    script: Option<Arc<dyn MotionScript>>,
    /// Слот гравитации, который обновляет `push_zero_gyro_up_to` по сценарию (подписка выдаётся только со сценарием).
    gravity: Arc<GravitySlot>,
    /// Каждый отсчёт, который источник отдал кольцу (без дыр сценария): независимый перечень для сверки с журналом.
    emitted: Mutex<Vec<GyroSample>>,
}

struct SubscriptionDropGuard(Arc<AtomicUsize>);
impl Drop for SubscriptionDropGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeMotionSource {
    pub fn new(gyro_available: bool) -> Arc<Self> {
        Self::build(gyro_available, None)
    }

    /// Источник со сценарием движения: те же 400 Гц, но скорости и дыры задаёт `script`, а гравитация (если сценарий её
    /// задаёт) доступна подпиской. Всё, что отдано кольцу, видно в [`Self::emitted_samples`].
    pub fn with_script(script: Arc<dyn MotionScript>) -> Arc<Self> {
        Self::build(true, Some(script))
    }

    fn build(gyro_available: bool, script: Option<Arc<dyn MotionScript>>) -> Arc<Self> {
        Arc::new(Self {
            ring: Arc::new(MotionRing::new(NonZeroUsize::new(4096).expect("capacity > 0"))),
            gyro_available: AtomicBool::new(gyro_available),
            active_subscriptions: Arc::new(AtomicUsize::new(0)),
            last_pushed_ns: Mutex::new(None),
            script,
            gravity: Arc::new(GravitySlot::new()),
            emitted: Mutex::new(Vec::new()),
        })
    }

    /// Все отсчёты, отданные кольцу за жизнь источника (по порядку времени; дыры сценария в списке отсутствуют).
    pub fn emitted_samples(&self) -> Vec<GyroSample> {
        self.emitted.lock().expect("замок").clone()
    }

    pub fn set_available(&self, available: bool) {
        self.gyro_available.store(available, Ordering::SeqCst);
    }

    pub fn active_gyro_subscriptions(&self) -> usize {
        self.active_subscriptions.load(Ordering::SeqCst)
    }

    /// Досыпает отсчёты гироскопа с шагом 2,5 мс (400 Гц) до `up_to_ns + 60 мс` включительно.
    pub fn push_zero_gyro_up_to(&self, up_to_ns: i64) {
        let mut last = self.last_pushed_ns.lock().expect("замок");
        let start = last.map_or(BASE_TS_NANOS - 60_000_000, |prev| prev + 2_500_000);
        let end = up_to_ns + 60_000_000;
        let mut t = start;
        while t <= end {
            // Без сценария — нулевая скорость; со сценарием `None` значит дыру датчика: отсчёта в кольце нет совсем.
            let velocity = match &self.script {
                None => Some(AngularVelocity {
                    x_rad_per_s: 0.0,
                    y_rad_per_s: 0.0,
                    z_rad_per_s: 0.0,
                }),
                Some(script) => script.velocity_at(t),
            };
            if let Some(velocity) = velocity {
                let sample = GyroSample {
                    time: BoottimeNanos::from_nanos(t),
                    velocity,
                };
                let _ = self.ring.push(sample);
                if self.script.is_some() {
                    self.emitted.lock().expect("замок").push(sample);
                }
            }
            *last = Some(t);
            t += 2_500_000;
        }
        // Гравитация обновляется на момент кадра, как у телефона (датчик гравитации медленнее гироскопа).
        if let Some(vector) = self.script.as_ref().and_then(|script| script.gravity_at(up_to_ns)) {
            self.gravity.publish(GravitySample {
                time: BoottimeNanos::from_nanos(up_to_ns),
                vector,
            });
        }
    }
}

impl MotionSource for FakeMotionSource {
    fn start_gyro(&self, _request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        if !self.gyro_available.load(Ordering::SeqCst) {
            return Err(SensorSourceError::SensorAbsent { sensor: "gyro" });
        }
        self.active_subscriptions.fetch_add(1, Ordering::SeqCst);
        Ok(GyroSubscription::new(
            Arc::clone(&self.ring),
            Box::new(SubscriptionDropGuard(Arc::clone(&self.active_subscriptions))),
        ))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent {
            sensor: "accelerometer",
        })
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        // Гравитацию выдаёт только сценарий, который её задаёт (первое чтение слота в нулевой момент — «ещё нет отсчёта»).
        let has_gravity = self
            .script
            .as_ref()
            .is_some_and(|script| script.gravity_at(BASE_TS_NANOS).is_some());
        if has_gravity {
            Ok(GravitySubscription::new(Arc::clone(&self.gravity), Box::new(())))
        } else {
            Err(SensorSourceError::SensorAbsent { sensor: "gravity" })
        }
    }
}

pub fn passport_for_camera(camera: &str) -> StreamPassport {
    StreamPassport {
        camera: camera_id(camera),
        raw_format: RawFormat::Raw16,
        buffer_size: FRAME_SIZE,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: FRAME_SIZE,
        },
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(FRAME_SIZE),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [u32::from(BLACK_LEVEL); 4],
            white_level: u32::from(WHITE_LEVEL),
        },
        vendor_processing: camera_contract::capabilities::VendorProcessingFlags {
            lens_shading: camera_contract::capabilities::LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: calibration(),
    }
}

pub fn test_noise_table() -> DeviceNoiseTable {
    let ch = ChannelNoise {
        shot: SHOT_COEFF,
        read: READ_COEFF,
    };
    let make_curve = |id: &str| {
        CameraNoiseCurve::new(
            CameraId::new(id).expect("идентификатор камеры валиден"),
            vec![
                IsoPoint {
                    iso: 100,
                    channels: [ch; 4],
                },
                IsoPoint {
                    iso: 6400,
                    channels: [ch; 4],
                },
            ],
        )
        .expect("кривая шума валидна")
    };
    DeviceNoiseTable::new(
        DeviceIdentity {
            manufacturer: "OnePlus".to_owned(),
            model: "CPH2447".to_owned(),
        },
        TableProvenance {
            tool: "test".to_owned(),
            session: "09".to_owned(),
            measured_on: "2026-12-04".to_owned(),
            series: vec!["synthetic".to_owned()],
            gate_tolerance: 0.25,
        },
        vec![make_curve("2"), make_curve("3")],
    )
    .expect("таблица шума валидна")
}

pub fn test_motion_profile() -> DeviceMotionProfile {
    let entry = |cam: &str| CameraMotionEntry {
        camera: cam.to_owned(),
        facing: ProfileFacing::Back,
        focal_px: 1000.0,
        principal_point_px: [256.0, 192.0],
        stabilization: OpticalStabilization::Absent,
        clock_offset_ns: 0,
        source: "test".to_owned(),
    };
    DeviceMotionProfile {
        schema: MOTION_PROFILE_SCHEMA.to_owned(),
        device: "Test CPH2447".to_owned(),
        cameras: vec![entry("2"), entry("3")],
    }
}

const REPO_LIGHT_PRESET: &str = include_str!("../../../../device-profiles/denoise/11-strength-light.json");
const REPO_STANDARD_PRESET: &str = include_str!("../../../../device-profiles/denoise/06-bilateral-default.json");
const REPO_STRONG_PRESET: &str = include_str!("../../../../device-profiles/denoise/11-strength-strong.json");

pub fn test_denoise_runtime(motion_source: Option<Arc<dyn MotionSource>>) -> ViewfinderDenoiseRuntime {
    let presets = DenoisePresetBank::from_json(REPO_LIGHT_PRESET, REPO_STANDARD_PRESET, REPO_STRONG_PRESET)
        .expect("тестовый банк пресетов Light/Standard/Strong валиден");
    ViewfinderDenoiseRuntime {
        presets: Arc::new(presets),
        noise_table: Some(Arc::new(test_noise_table())),
        motion_profile: Some(Arc::new(test_motion_profile())),
        motion_source,
        policy_config: Default::default(),
        active_warp_slot: Default::default(),
    }
}

pub fn render_config(
    mode: ViewfinderDenoiseMode,
    alignment: ViewfinderDenoiseAlignment,
    preview_scale: ViewfinderPreviewScale,
) -> RenderLoopConfig {
    render_config_with_denoise(
        ViewfinderDenoiseConfig {
            mode,
            alignment,
            policy: render_loop::config::ViewfinderDenoisePolicy::Manual {
                layers: render_loop::config::ViewfinderDenoiseManualLayers::ALL_ON,
            },
            ..ViewfinderDenoiseConfig::default()
        },
        preview_scale,
    )
}

pub fn render_config_with_denoise(
    denoise: ViewfinderDenoiseConfig,
    preview_scale: ViewfinderPreviewScale,
) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        viewfinder: ViewfinderConfig {
            preview_scale,
            denoise,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

enum RuntimeAttachment {
    Denoise {
        motion: Option<Arc<dyn MotionSource>>,
        use_noise_table: bool,
    },
    BaselineWithoutDenoise,
}

/// Полный стенд видоискателя с шумодавом, гироскопом и подставным потоком RAW.
pub struct DenoiseBench {
    pub backend: VulkanDisplayBackend,
    pub stream: RawFrameStream,
    pub passport: Arc<StreamPassport>,
    pub epoch: StreamEpoch,
    pub returned: Arc<Returned>,
    pub motion: Option<Arc<FakeMotionSource>>,
    pub specs: Arc<Mutex<HashMap<i64, FrameSpec>>>,
    pub ae_proposals: ExposureProposalChannel,
    pub awb_reader: AwbStatisticsReader,
    pub frame_index: u64,
    pub shown_frames: u64,
}

impl DenoiseBench {
    pub fn start(
        config: &RenderLoopConfig,
        with_motion: Option<Arc<FakeMotionSource>>,
        use_noise_table: bool,
    ) -> Option<Self> {
        let motion_dyn = with_motion.as_ref().map(|m| Arc::clone(m) as Arc<dyn MotionSource>);
        Self::start_inner(
            config,
            with_motion,
            RuntimeAttachment::Denoise {
                motion: motion_dyn,
                use_noise_table,
            },
        )
    }

    pub fn start_without_denoise_runtime(config: &RenderLoopConfig) -> Option<Self> {
        Self::start_inner(config, None, RuntimeAttachment::BaselineWithoutDenoise)
    }

    fn start_inner(
        config: &RenderLoopConfig,
        motion_handle: Option<Arc<FakeMotionSource>>,
        attachment: RuntimeAttachment,
    ) -> Option<Self> {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            ..RawFrameStreamConfig::default()
        });
        let specs: Arc<Mutex<HashMap<i64, FrameSpec>>> = Arc::new(Mutex::new(HashMap::new()));
        let importer_specs = Arc::clone(&specs);
        let white = held_white(4000.0);
        let mut backend = headless_camera_backend_with_white_or_skip(
            config,
            stream.viewfinder(),
            Box::new(move |context| {
                Ok(Box::new(PatternedImporter {
                    context: context.clone(),
                    specs: Arc::clone(&importer_specs),
                    entries: HashMap::new(),
                    counters: ImportCacheCounters::default(),
                }))
            }),
            white,
        )?;
        let ae_proposals = ExposureProposalChannel::new();
        backend = backend.with_auto_exposure(AutoExposureLinks {
            directives: DirectiveSlot::new(),
            proposals: ae_proposals.clone(),
        });
        if let RuntimeAttachment::Denoise {
            motion,
            use_noise_table,
        } = attachment
        {
            let mut runtime = test_denoise_runtime(motion);
            if !use_noise_table {
                runtime.noise_table = None;
            }
            backend = backend.with_denoise_runtime(runtime);
        }
        let awb_reader = backend.awb_statistics();

        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 1), SURFACE_SIZE)
            .expect("surface присоединяется");
        let passport = Arc::new(passport_for_camera("2"));
        let epoch = stream.producer().begin_stream(Arc::clone(&passport)).epoch;
        Some(Self {
            backend,
            stream,
            passport,
            epoch,
            returned: Arc::new(Returned::default()),
            motion: motion_handle,
            specs,
            ae_proposals,
            awb_reader,
            frame_index: 0,
            shown_frames: 0,
        })
    }

    /// Подаёт камере следующий кадр сцены (картинка и результат захвата), но не рисует его: кадр забирает вызывающий
    /// (показ видоискателя в [`Self::push_next_frame`] или шаг видео в тестах границы сцены).
    pub fn offer_next_frame(&mut self, opts: OfferOptions) {
        let idx = self.shown_frames;
        let sensor_ts = BASE_TS_NANOS + FRAME_STEP_NANOS * i64::try_from(idx).expect("ts");
        if let Some(m) = self.motion.as_ref() {
            m.push_zero_gyro_up_to(sensor_ts);
        }
        self.specs.lock().expect("замок").insert(sensor_ts, opts.spec);

        let producer = self.stream.producer();
        let now = Instant::now();
        producer.offer_frame(
            self.epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(sensor_ts),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(FakeFrame::new(sensor_ts, Arc::clone(&self.returned))),
            },
            now,
        );
        if opts.with_paired_meta {
            producer.offer_capture_result(
                self.epoch,
                FrameCaptureDetails {
                    result: CaptureResultMeta {
                        frame_number: FrameNumber(i64::try_from(idx + 1).expect("seq")),
                        sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
                        exposure_time: Some(Duration::from_millis(opts.exposure_ms)),
                        sensitivity_iso: opts.sensitivity_iso,
                        reported_frame_duration: None,
                        rolling_shutter_skew: Some(Duration::from_millis(5)),
                        three_a: camera_contract::three_a::ThreeAResultState::unreported(
                            camera_contract::three_a::RequestOrigin::Repeating,
                        )
                        .with_exposure_stamp(
                            camera_contract::exposure_stamp::ExposureStamp::FromTarget {
                                compensation: camera_contract::control::ExposureBias::NONE,
                            },
                        ),
                    },
                    color: capture_hints(),
                },
                now,
            );
        }
        self.shown_frames += 1;
    }

    pub fn push_next_frame(&mut self, opts: OfferOptions) {
        self.offer_next_frame(opts);
        let prev_processed = self.diag().counters.frames_processed;
        self.frame_index = present_until_processed(&mut self.backend, self.frame_index, prev_processed + 1);
    }

    pub fn restart_stream_on_camera(&mut self, camera: &str) {
        self.stream.producer().end_stream(self.epoch);
        let passport = Arc::new(passport_for_camera(camera));
        self.epoch = self.stream.producer().begin_stream(Arc::clone(&passport)).epoch;
        self.passport = passport;
    }

    pub fn present_recompose(&mut self) {
        assert_presented_or_skipped(self.backend.render_and_present(timing(self.frame_index)));
        self.frame_index += 1;
    }

    pub fn apply(&mut self, cmd: ViewfinderCommand) {
        let outcome = self.backend.apply_viewfinder_command(cmd);
        assert!(
            matches!(
                outcome,
                ViewfinderCommandOutcome::Applied | ViewfinderCommandOutcome::AlreadyInEffect
            ),
            "неожиданный исход команды: {outcome:?}"
        );
    }

    pub fn diag(&mut self) -> ViewfinderDiagnostics {
        self.backend.diagnostics().viewfinder.expect("диагностика видоискателя")
    }

    pub fn read_image(&self) -> ViewfinderReadback {
        self.backend
            .read_viewfinder_image()
            .expect("readback")
            .expect("изображение видоискателя")
    }

    pub fn finish(mut self) {
        self.stream.producer().end_stream(self.epoch);
        assert!(self.backend.detach().is_some(), "окно возвращено");
        let counters = self.stream.counters();
        assert_eq!(counters.leaked_leases, 0, "{counters:?}");
        assert_eq!(counters.frames_outstanding, 0, "{counters:?}");
        assert_no_validation_errors(self.backend.context());
    }
}
