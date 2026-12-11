//! Дубль кадра фронталки не стоит живого кадра (пакет P2d, п. 2): фронталка 30 к/с в файле 60 к/с пишет дубль сразу,
//! вторым изображением того же шага. Если следующий живой кадр уже лежит в очереди раньше слота дубля (всплеск кадров
//! после простоя потока), дубль отдаётся ему: не пишется и считается в группе повторов (`front_duplicate_collided`),
//! а живой кадр идёт в файл. Охрана монотонности меток не отбрасывает ни одного живого кадра.
//!
//! Проверяем результат записи (метки реально поставленных в кодер кадров и счётчики), а не вызовы.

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
use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::CropAspect;
use camera_contract::zoom::{ZoomFraming, ZoomRatio};
use lens_flip_rig::{
    BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, InspectLog, InspectingHeadlessSink, lens_catalog,
    offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::path_timing::ThroughChainReason;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoStabilizationAttachConfig, ViewfinderCommand, ViewfinderCommandOutcome,
    ViewfinderFraming,
};
use render_loop::vulkan_backend::VIDEO_ENCODER_LANES;
use support::{Journal, fake_surface};
use video_contract::{HorizonBehavior, StabilizationMode, VideoFps};
use video_path_rig::{START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec, stop_and_disarm};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Период файла 60 к/с в наносекундах.
const FILE_PERIOD_NS: i64 = 16_666_666;
/// Шаг тика показа стенда.
const TICK_NS: i64 = 16_666_667;
/// Расстояние между кадрами внутри всплеска: заметно меньше периода файла, дубль первого кадра не успел бы встать.
const BURST_SPACING_NS: i64 = 5_000_000;
/// Кадров во всплеске: очередь видоискателя стенда вмещает два кадра, третий был бы вытеснен (это потеря очереди,
/// а не предмет этого теста).
const BURST_FRAMES: i64 = 2;
/// Шаг меток сенсора фронталки 30 к/с.
const SENSOR_PERIOD_30_NS: i64 = 33_333_333;
/// Ровных кадров до всплеска: набирают опору темпа камеры, чтобы всплеск не выглядел потерей камеры.
const EVEN_FRAMES_BEFORE_BURST: i64 = 5;
/// Живых кадров фронталки в сценарии: ровные, всплеск из двух, один ровный после него.
const LIVE_FRAMES: usize = 8;
/// Кадров всплеска, идущих быстрее файла: дубль им не положен.
const FRAMES_FASTER_THAN_THE_FILE: usize = 1;
/// Кадров всплеска, у которых следующий кадр уже в очереди раньше слота дубля (первый кадр всплеска).
const DUPLICATES_GIVEN_TO_LIVE_FRAMES: usize = 1;

/// Стабилизация видео в прогоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BurstStabilization {
    /// Выходы идут сразу по приходу кадров: следующий кадр лежит в очереди видоискателя.
    Off,
    /// Режим `Standard` с окном look-ahead: следующий кадр на выход уже взят из очереди и ждёт в окне стабилизатора.
    Standard,
}

/// Окно look-ahead стенда со стабилизацией, кадров.
const LOOK_AHEAD_FRAMES: u32 = 3;

/// Итог прогона всплеска.
struct BurstOutcome {
    routes: render_loop::path_timing::EncoderRouteCounters,
    probe: render_loop::viewfinder::VideoProbeSinkDiagnostics,
    /// `(номер показа, метка)` кадров, поставленных в кодер.
    presented: Vec<(u32, i64)>,
}

/// Снимает сценарий «ровные кадры → всплеск из двух → ровные» на фронталке 30 к/с в файле 60 к/с.
fn run_burst(stabilization: BurstStabilization) -> Option<BurstOutcome> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_look_ahead_frames: if stabilization == BurstStabilization::Standard {
            LOOK_AHEAD_FRAMES
        } else {
            0
        },
        ..RawFrameStreamConfig::default()
    });
    let gyro = denoise_rig::FakeMotionSource::new(true);
    let mut backend = headless_camera_backend_with_white_or_skip(
        &render_config(),
        stream.viewfinder(),
        Box::new(|ctx| Ok(Box::new(BullseyeImporter::new(ctx.clone())))),
        held_white(MANUAL_KELVIN),
    )?;
    if stabilization == BurstStabilization::Standard {
        backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&gyro) as _)));
    }
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 20), DISPLAY_SIZE)
        .expect("surface");
    let catalog = lens_catalog();
    let epoch = stream
        .producer()
        .begin_stream(Arc::new(passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270)))
        .epoch;
    let ret = Arc::new(Returned::default());
    let log = Arc::new(Mutex::new(InspectLog::default()));
    let sink = InspectingHeadlessSink::new(backend.context(), VIDEO_ENCODER_LANES, ENCODER_EXTENT, Arc::clone(&log))
        .with_direct_write();
    if !render_loop::vulkan_backend::VideoProbeSinkBackend::supports_direct_write(&sink) {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return None;
    }
    let mut spec = arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    if stabilization == BurstStabilization::Standard {
        spec = VideoArmSpec {
            stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
            stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
                mode: StabilizationMode::Standard,
                look_ahead_frames: LOOK_AHEAD_FRAMES as usize,
                horizon_behavior: HorizonBehavior::Disabled,
                ois_mode: OisCompensationMode::PureGyro,
                horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
                ..Default::default()
            }),
            ..spec
        };
    }
    arm_and_attach_sink(&mut backend, spec, Box::new(sink), START_AT_ANY_FRAME);
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Zoom(ZoomFraming {
                aspect: CropAspect::LongToShort { long: 16, short: 9 },
                facing: LensFacing::Front,
                ratio: ZoomRatio::ONE,
                catalog: Arc::clone(&catalog),
            }),
            destination: FramingDestination::Configured,
        })),
        ViewfinderCommandOutcome::Applied
    );

    let mut sequence = 1_i64;
    let mut now_ns = GRAY_TS;
    // Расписание кадров: метка сенсора и номер тика, на котором кадр приходит. Метки сдвинуты от `GRAY_TS`, так
    // что к приходу кадр уже «снят». Ритм ровный (30 к/с), кроме всплеска: второй кадр пары идёт через 5 мс
    // после первого и приходит вместе с ним, а кадр после всплеска опять через обычный шаг.
    let first_ts_ns = GRAY_TS - 8_000_000;
    let mut schedule: Vec<(i64, u64)> = (0..EVEN_FRAMES_BEFORE_BURST)
        .map(|index| (first_ts_ns + index * SENSOR_PERIOD_30_NS, 2 * index as u64))
        .collect();
    let burst_first_ts_ns = first_ts_ns + EVEN_FRAMES_BEFORE_BURST * SENSOR_PERIOD_30_NS;
    let burst_tick = 2 * EVEN_FRAMES_BEFORE_BURST as u64;
    for index in 0..BURST_FRAMES {
        schedule.push((burst_first_ts_ns + index * BURST_SPACING_NS, burst_tick));
    }
    let after_burst_ts_ns = burst_first_ts_ns + (BURST_FRAMES - 1) * BURST_SPACING_NS + SENSOR_PERIOD_30_NS;
    schedule.push((after_burst_ts_ns, burst_tick + 2));
    assert_eq!(schedule.len(), LIVE_FRAMES);
    // Под стабилизацией выход отстаёт от входа на окно look-ahead: добавляем ровные кадры, чтобы всплеск дошёл до файла.
    let mut last_tick = burst_tick + 3;
    if stabilization == BurstStabilization::Standard {
        for extra in 1..=i64::from(LOOK_AHEAD_FRAMES) + 2 {
            schedule.push((
                after_burst_ts_ns + extra * SENSOR_PERIOD_30_NS,
                burst_tick + 2 + 2 * extra as u64,
            ));
        }
        last_tick = burst_tick + 4 + 2 * (i64::from(LOOK_AHEAD_FRAMES) as u64 + 2);
    }

    for tick in 0..=last_tick {
        gyro.push_zero_gyro_up_to(now_ns + TICK_NS);
        for &(sensor_ts_ns, _) in schedule.iter().filter(|(_, offer_tick)| *offer_tick == tick) {
            offer_with_noise(&stream, epoch, sensor_ts_ns, sequence, &ret);
            sequence += 1;
        }
        now_ns += TICK_NS;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(tick, now_ns)));
        viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
    }
    viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);

    let diagnostics = backend.diagnostics();
    let routes = diagnostics.video_path_timing.encoder_routes;
    let probe = diagnostics.viewfinder.expect("vf").video_probe;
    let presented = log.lock().expect("log").presented.clone();
    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    let counters = stream.counters();
    assert_eq!(counters.leaked_leases, 0, "{counters:?}");
    assert_no_validation_errors(backend.context());
    Some(BurstOutcome {
        routes,
        probe,
        presented,
    })
}

#[test]
fn a_burst_of_front_frames_loses_no_live_frame_and_the_skipped_duplicates_are_counted_as_repeats() {
    let Some(BurstOutcome {
        routes,
        probe,
        presented,
    }) = run_burst(BurstStabilization::Off)
    else {
        return;
    };
    assert_eq!(
        routes.direct, LIVE_FRAMES as u64,
        "все живые кадры фронталки идут прямой записью: {routes:?}"
    );
    assert_eq!(
        routes.through_chain_for(ThroughChainReason::NoReservedImage),
        0,
        "{routes:?}"
    );
    assert_eq!(
        probe.non_monotonic_dropped.total(),
        0,
        "охрана монотонности не отбросила ни одного живого кадра: {probe:?}"
    );
    assert_eq!(
        probe.drops_queue_overflow + probe.drops_camera_lost + probe.drops_encoder_busy,
        0,
        "{probe:?}"
    );
    assert_eq!(
        probe.front_duplicate_collided, DUPLICATES_GIVEN_TO_LIVE_FRAMES as u64,
        "дубли, отданные живым кадрам всплеска, посчитаны: {probe:?}"
    );
    // Второму кадру всплеска дубль не положен вовсе: он идёт через 5 мс после первого, то есть быстрее файла
    // (`wants_front_duplicate`: дубль только кадру, за которым интервал не меньше порога полной частоты).
    let written_duplicates = LIVE_FRAMES - DUPLICATES_GIVEN_TO_LIVE_FRAMES - FRAMES_FASTER_THAN_THE_FILE;
    assert_eq!(probe.front_doubled_frames, written_duplicates as u64, "{probe:?}");
    assert_eq!(
        probe.front_duplicate_unwritten, 0,
        "отданный дубль не считается невписанным: {probe:?}"
    );

    assert_eq!(
        presented.len(),
        LIVE_FRAMES + written_duplicates,
        "в кодер поставлены все живые кадры и только записанные дубли: {presented:?}"
    );
    assert!(
        presented.windows(2).all(|pair| pair[1].1 > pair[0].1),
        "метки кодера строго растут: {presented:?}"
    );
    // Ровная часть: у каждого записанного дубля метка ровно на период файла позже его кадра.
    let exact_period_steps = presented
        .windows(2)
        .filter(|pair| pair[1].1 - pair[0].1 == FILE_PERIOD_NS)
        .count();
    assert_eq!(
        exact_period_steps, written_duplicates,
        "каждый записанный дубль стоит ровно на период файла после своего кадра: {presented:?}"
    );
}

#[test]
fn a_burst_under_stabilization_also_loses_no_live_frame_because_the_next_output_is_asked_from_the_look_ahead_window() {
    let Some(BurstOutcome {
        routes,
        probe,
        presented,
    }) = run_burst(BurstStabilization::Standard)
    else {
        return;
    };
    assert_eq!(
        probe.non_monotonic_dropped.total(),
        0,
        "ни один живой кадр не отброшен охраной монотонности: {probe:?}"
    );
    assert_eq!(
        probe.drops_queue_overflow + probe.drops_camera_lost + probe.drops_encoder_busy + probe.drops_encoder_error,
        0,
        "{probe:?}"
    );
    assert_eq!(
        probe.front_duplicate_collided, 1,
        "дубль первого кадра всплеска отдан следующему кадру из окна look-ahead: {probe:?}"
    );
    assert!(
        presented.windows(2).all(|pair| pair[1].1 > pair[0].1),
        "метки кодера строго растут: {presented:?}"
    );
    assert_eq!(
        routes.through_chain_total(),
        0,
        "все кадры файла идут прямой записью, ни одного через копию: {routes:?}"
    );
}
