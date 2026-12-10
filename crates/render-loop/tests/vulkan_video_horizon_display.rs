//! Сквозной путь «окно в мир» поверх настоящего `VulkanDisplayBackend` (RADV) и настоящего стабилизатора:
//! гравитация телефона -> крен камеры -> контр-вращение кадра файла -> диагностика (`horizon`, `display_roll`).
//!
//! Это же доказательство ЗНАКА по всей цепочке: камера завалена на +10° ПО ЧАСОВОЙ (для зрителя буфера) -> стабилизатор
//! выравнивает файл поворотом на -10° -> превью обязано повернуть кадр файла обратно, на -10° (ПРОТИВ часовой на экране),
//! чтобы горизонт на экране остался параллелен настоящему. Пиксели экрана headless-стенда прочитать нельзя; наклон
//! картинки на читаемой цели проверяют `pipelines/display_roll_tests.rs`, а здесь — что нужный угол доходит до
//! компоновщика из настоящего стабилизатора и что кодер поворота не получает.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};

use camera_contract::geometry::SensorOrientation;
use lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    HorizonLeveling, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoProbeSinkDiagnostics, VideoStabilizationAttachConfig,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravitySlot, GravitySubscription, GravityVector};
use shell_contract::motion::{GyroRequest, GyroSubscription, MotionSource, OrientationSubscription, SensorSourceError};
use support::{Journal, fake_surface};
use video_contract::{HorizonBehavior, StabilizationMode, VideoFps};
use video_path_rig::{EncoderLog, RecordingSink, START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec, disarm_and_settle};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode, VideoOrientationHint};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

const LOOK_AHEAD: u32 = 3;
const FRAME_STEP_NS: i64 = 16_666_667;
/// Кадров, достаточных для окончания плавного включения горизонта (0,4 с) и заполнения окна look-ahead.
const SETTLE_FRAMES: usize = 70;
const GRAVITY_MPS2: f32 = 9.81;

/// Источник датчиков: гироскоп стоит (нулевые отсчёты), гравитация — заданный наклон, обновляется на каждый кадр.
struct TiltedPhone {
    gyro: Arc<denoise_rig::FakeMotionSource>,
    gravity: Arc<GravitySlot>,
    up_in_device: [f32; 3],
}

impl TiltedPhone {
    /// Телефон, у которого камера (сенсор `Degrees90`, задняя) завалена на `clockwise_deg` по часовой для зрителя буфера.
    ///
    /// Вертикаль в осях устройства для крена `θ` — `(cos θ, sin θ, 0)` (при `θ = 0` «верх мира» — `+x` устройства: альбом,
    /// сенсор `Degrees90`); тот же вектор у модульных тестов трекера вертикали `video-stabilization`.
    fn new(clockwise_deg: f32) -> Arc<Self> {
        let theta = clockwise_deg.to_radians();
        Arc::new(Self {
            gyro: denoise_rig::FakeMotionSource::new(true),
            gravity: Arc::new(GravitySlot::new()),
            up_in_device: [theta.cos(), theta.sin(), 0.0],
        })
    }

    /// Показание гравитации и гироскопа на момент кадра `now_ns`.
    fn publish_at(&self, now_ns: i64) {
        self.gyro.push_zero_gyro_up_to(now_ns);
        self.gravity.publish(GravitySample {
            time: BoottimeNanos::from_nanos(now_ns),
            vector: GravityVector {
                x: GRAVITY_MPS2 * self.up_in_device[0],
                y: GRAVITY_MPS2 * self.up_in_device[1],
                z: GRAVITY_MPS2 * self.up_in_device[2],
            },
        });
    }
}

impl MotionSource for TiltedPhone {
    fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        self.gyro.start_gyro(request)
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent {
            sensor: "accelerometer",
        })
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        Ok(GravitySubscription::new(Arc::clone(&self.gravity), Box::new(())))
    }
}

/// Итог прогона: диагностика приёмника видеопробы и журнал кодера.
struct Outcome {
    probe: VideoProbeSinkDiagnostics,
    encoder: Arc<Mutex<EncoderLog>>,
}

/// Снимает `SETTLE_FRAMES` кадров неподвижной сцены под заваленной на `clockwise_deg` камерой в режиме `behavior`.
fn run_scene(clockwise_deg: f32, behavior: HorizonBehavior, crop_policy: HorizonLevelingCropPolicy) -> Option<Outcome> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_look_ahead_frames: LOOK_AHEAD,
        ..RawFrameStreamConfig::default()
    });
    let phone = TiltedPhone::new(clockwise_deg);
    let mut backend = headless_camera_backend_with_white_or_skip(
        &render_config(),
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
        held_white(MANUAL_KELVIN),
    )?;
    let mut runtime = denoise_rig::test_denoise_runtime(Some(Arc::clone(&phone) as _));
    runtime.active_warp_slot = Default::default();
    backend = backend.with_denoise_runtime(runtime);
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let epoch = stream.producer().begin_stream(passport).epoch;
    let returned = Arc::new(Returned::default());

    let spec = VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: StabilizationMode::Horizon,
            look_ahead_frames: LOOK_AHEAD as usize,
            horizon_behavior: behavior,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: crop_policy,
            orientation_hint: VideoOrientationHint::Landscape0,
            ..Default::default()
        }),
        ..arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    };
    let (sink, encoder) = RecordingSink::new(backend.context(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(&mut backend, spec, Box::new(sink), START_AT_ANY_FRAME);

    let mut now_ns = GRAY_TS;
    for frame in 0..SETTLE_FRAMES {
        now_ns += FRAME_STEP_NS;
        phone.publish_at(now_ns);
        offer_with_noise(&stream, epoch, now_ns, frame as i64 + 1, &returned);
        assert_presented_or_skipped(backend.render_with_video_steps(timing_at(frame as u64, now_ns)));
    }
    let probe = backend
        .diagnostics()
        .viewfinder
        .expect("диагностика видоискателя")
        .video_probe;
    // Кодер отпускается снятием взвода; лог остаётся.
    disarm_and_settle(&mut backend);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
    Some(Outcome { probe, encoder })
}

/// Камера завалена на +10° по часовой: контр-вращение −10° (против часовой), показ повёрнут на тот же угол, кодер — нет.
#[test]
fn a_camera_tilted_clockwise_gives_a_counter_clockwise_display_roll_and_an_untouched_encoder() {
    let Some(outcome) = run_scene(10.0, HorizonBehavior::Full360Lock, HorizonLevelingCropPolicy::NoUpscale) else {
        return;
    };
    let horizon = outcome
        .probe
        .horizon
        .expect("факты о горизонте последнего кадра цепочки");
    let counter_deg = horizon.counter_rotation_rad.to_degrees();
    assert!(
        (counter_deg + 10.0).abs() < 0.8,
        "камера +10° по часовой -> контр-вращение ≈ -10° (против часовой), получено {counter_deg}°"
    );
    assert!(!horizon.missing_reference, "вертикаль известна: {horizon:?}");
    assert_eq!(horizon.leveling, HorizonLeveling::Level, "в пределе угла: файл ровный");
    assert!(
        horizon.file_tilt_rad.is_some_and(|tilt| tilt.abs().to_degrees() < 0.8),
        "горизонт в файле выровнен: {horizon:?}"
    );

    let applied = outcome.probe.display_roll.expect("поворот ушёл в компоновщик показа");
    assert!(
        (f64::from(applied.screen_clockwise_rad) - horizon.counter_rotation_rad).abs() < 1e-5,
        "без зеркала экранный угол = контр-вращению: {applied:?} против {horizon:?}"
    );
    assert!(
        applied.screen_clockwise_rad < 0.0,
        "на экране против часовой: {applied:?}"
    );
    assert!(applied.zoom > 1.0, "угол закрыт увеличением: {applied:?}");
    assert_eq!(outcome.probe.display_roll_rejected, 0);
    assert_eq!(outcome.probe.display_roll_skipped_dual_cam, 0);

    // Кодер получил кадры, и ни одно окно, с которым они скомпонованы в файл, не несёт поворота показа.
    let log = outcome.encoder.lock().expect("журнал кодера");
    assert!(!log.composed_windows.is_empty(), "кадры дошли до кодера");
    assert!(
        log.composed_windows
            .iter()
            .all(|(window, _)| window.display_roll().is_none()),
        "кодер не получает контр-вращения превью"
    );
}

/// Ровная камера: контр-вращения нет, показ без поворота (как до появления «окна в мир»).
#[test]
fn a_level_camera_gives_no_display_roll() {
    let Some(outcome) = run_scene(0.0, HorizonBehavior::Full360Lock, HorizonLevelingCropPolicy::NoUpscale) else {
        return;
    };
    let horizon = outcome.probe.horizon.expect("факты о горизонте");
    assert!(horizon.counter_rotation_rad.to_degrees().abs() < 0.8, "{horizon:?}");
    match outcome.probe.display_roll {
        None => {}
        Some(applied) => assert!(
            applied.screen_clockwise_rad.to_degrees().abs() < 0.8,
            "поворот ровной камеры не больше шума: {applied:?}"
        ),
    }
}

/// Крен больше предела `Leveling`: стабилизатор честно сообщает «упёрлись», остаток завала положителен (камера по часовой).
#[test]
fn a_tilt_beyond_the_leveling_range_is_reported_as_at_limit() {
    let Some(outcome) = run_scene(50.0, HorizonBehavior::Leveling, HorizonLevelingCropPolicy::FixedScale) else {
        return;
    };
    let horizon = outcome.probe.horizon.expect("факты о горизонте");
    match horizon.leveling {
        HorizonLeveling::AtLimit { residual_roll_rad } => assert!(
            residual_roll_rad > 0.05,
            "остаток завала по часовой знак сохраняет: {residual_roll_rad}"
        ),
        HorizonLeveling::Level => panic!("крен 50° за пределом Leveling, а файл объявлен ровным: {horizon:?}"),
    }
    assert!(
        horizon.counter_rotation_rad < 0.0 && horizon.counter_rotation_rad.to_degrees() > -50.0,
        "поправка меньше крена камеры: {horizon:?}"
    );
}
