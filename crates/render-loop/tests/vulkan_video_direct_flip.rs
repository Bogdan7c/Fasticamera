//! Переворот камеры внутри файла при прямой записи (пакет P2c, п. 1 и 3): кадры новой камеры повёрнуты на 180°
//! относительно начала файла, а фронталка 30 к/с в файле 60 к/с пишется дважды — и то и другое БЕЗ прохода переноса.
//!
//! Сценарий тот же, что у `vulkan_video_lens_flip` (тыл `90°` → пауза → фронталка `270°` 30 к/с → тыл), но приёмник
//! отдаёт картинки под прямую запись. Проверяем результат шагов, а не вызовы:
//! * все живые кадры (и тыла, и фронталки, и дубли) пошли прямой записью: счётчик `direct` равен числу кадров файла,
//!   причин «поворот» и «нет прямой записи» нет;
//! * проход переноса записывался только для заполнителей паузы (все они размытые), ни одного живого кадра;
//! * каждый кадр фронталки записан дважды — сразу, вторая картинка того же шага (4 кадра → 4 дубля), метки строго
//!   растут, дубль ровно на период файла позже кадра.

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
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, InspectLog, InspectingHeadlessSink,
    lens_catalog, offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::config::{PreviewScalePolicy, RenderLoopConfig, VideoPathAbConfig};
use render_loop::path_timing::{AppliedPreviewScale, ThroughChainReason};
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, ViewfinderCommand,
    ViewfinderCommandOutcome, ViewfinderFraming,
};
use render_loop::vulkan_backend::VIDEO_ENCODER_LANES;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::held_limit::HeldImagesLimit;
use video_path_rig::{START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Период файла 60 к/с в наносекундах (метка дубля сдвинута ровно на него).
const FILE_PERIOD_NS: i64 = 16_666_666;
/// Шаг тика показа стенда.
const TICK_NS: i64 = 16_666_667;
/// Сколько картинок кодера одновременно держит приложение на телефоне при умолчании запроса (`минимум + 2`).
const HELD_IMAGES_LIMIT: usize = 3;

fn unified_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

fn framing(facing: LensFacing, catalog: &Arc<camera_contract::zoom::ZoomCatalog>) -> ViewfinderCommand {
    ViewfinderCommand::SetFraming(ViewfinderFraming {
        crop: FramingCrop::Zoom(ZoomFraming {
            aspect: CropAspect::LongToShort { long: 16, short: 9 },
            facing,
            ratio: ZoomRatio::ONE,
            catalog: Arc::clone(catalog),
        }),
        destination: FramingDestination::Configured,
    })
}

/// Конфигурация с половинным превью прямых шагов (то, что телефон выбирает для экрана).
fn half_preview_config() -> RenderLoopConfig {
    let base = render_config();
    RenderLoopConfig {
        video_path_ab: VideoPathAbConfig {
            preview_scale: PreviewScalePolicy::AlwaysHalf,
            ..base.video_path_ab.clone()
        },
        ..base
    }
}

#[test]
fn a_camera_flip_and_a_doubled_front_camera_are_written_straight_into_the_encoder_images() {
    run_flip_scenario(render_config(), AppliedPreviewScale::Full);
}

#[test]
fn the_same_flip_and_doubling_under_the_half_preview_loses_no_frame_and_needs_no_full_picture() {
    run_flip_scenario(half_preview_config(), AppliedPreviewScale::Half);
}

fn run_flip_scenario(cfg: RenderLoopConfig, expected_preview: AppliedPreviewScale) {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let Some(mut backend) = headless_camera_backend_with_white_or_skip(
        &cfg,
        stream.viewfinder(),
        Box::new(|ctx| Ok(Box::new(BullseyeImporter::new(ctx.clone())))),
        held_white(MANUAL_KELVIN),
    ) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 20), DISPLAY_SIZE)
        .expect("surface");
    let catalog = lens_catalog();
    let mut epoch = stream
        .producer()
        .begin_stream(Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90)))
        .epoch;
    let ret = Arc::new(Returned::default());
    let log = Arc::new(Mutex::new(InspectLog::default()));
    let sink = InspectingHeadlessSink::new(backend.context(), VIDEO_ENCODER_LANES, ENCODER_EXTENT, Arc::clone(&log))
        .with_direct_write();
    if !sink_supports_direct(&sink) {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    // Как у телефона с запасом `DEFAULT_ENCODER_IMAGES_HELD`: кадр + дубль/заполнитель держатся одновременно.
    let (sink, held) = HeldImagesLimit::new(Box::new(sink), HELD_IMAGES_LIMIT);
    arm_and_attach_sink(&mut backend, unified_60(), Box::new(sink), START_AT_ANY_FRAME);
    assert_eq!(
        backend.apply_viewfinder_command(framing(LensFacing::Back, &catalog)),
        ViewfinderCommandOutcome::Applied
    );

    let mut tick = 0_u64;
    let mut sequence = 1_i64;
    let mut now_ns = GRAY_TS;
    let mut run_tick = |backend: &mut render_loop::vulkan_backend::VulkanDisplayBackend, now_ns: &mut i64| {
        *now_ns += TICK_NS;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(tick, *now_ns)));
        viewfinder_rig::flush_encoder_presents(backend, *now_ns);
        tick += 1;
    };

    // 1. Тыл: четыре живых кадра.
    for _ in 0..4 {
        now_ns += 0;
        offer_with_noise(&stream, epoch, now_ns + TICK_NS - 20_000_000, sequence, &ret);
        sequence += 1;
        run_tick(&mut backend, &mut now_ns);
    }
    // 2. Тыл закрыт: пауза, в файл идут размытые заполнители (это проходы переноса, но не кадры камеры).
    stream.producer().end_stream(epoch);
    for _ in 0..15 {
        run_tick(&mut backend, &mut now_ns);
    }
    // 3. Фронталка (`270°`, 30 к/с внутри 60 к/с): четыре кадра, между ними тик без кадра.
    assert_eq!(
        backend.apply_viewfinder_command(framing(LensFacing::Front, &catalog)),
        ViewfinderCommandOutcome::Applied
    );
    epoch = stream
        .producer()
        .begin_stream(Arc::new(passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270)))
        .epoch;
    for _ in 0..4 {
        offer_with_noise(&stream, epoch, now_ns + TICK_NS - 25_000_000, sequence, &ret);
        sequence += 1;
        run_tick(&mut backend, &mut now_ns);
        run_tick(&mut backend, &mut now_ns);
    }
    // 4. Обратно на тыл.
    stream.producer().end_stream(epoch);
    run_tick(&mut backend, &mut now_ns);
    assert_eq!(
        backend.apply_viewfinder_command(framing(LensFacing::Back, &catalog)),
        ViewfinderCommandOutcome::Applied
    );
    epoch = stream
        .producer()
        .begin_stream(Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90)))
        .epoch;
    for _ in 0..3 {
        offer_with_noise(&stream, epoch, now_ns + TICK_NS - 20_000_000, sequence, &ret);
        sequence += 1;
        run_tick(&mut backend, &mut now_ns);
    }
    viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);

    let diagnostics = backend.diagnostics();
    assert_eq!(
        diagnostics.video_path_timing.applied_preview, expected_preview,
        "размер превью прямых шагов"
    );
    let routes = diagnostics.video_path_timing.encoder_routes;
    let probe = diagnostics.viewfinder.expect("vf").video_probe;
    // 4 + 4 + 3 живых кадра и 4 дубля фронталки: все прямой записью.
    assert_eq!(
        routes.direct, 11,
        "живые кадры тыла, фронталки (повёрнутой на 180°) и тыла после возврата — прямой записью: {routes:?}"
    );
    for reason in [
        ThroughChainReason::RelativeQuarterTurn,
        ThroughChainReason::ChainNeedsScale,
        ThroughChainReason::DirectWriteUnavailable,
        ThroughChainReason::NoReservedImage,
    ] {
        assert_eq!(routes.through_chain_for(reason), 0, "{reason:?}: {routes:?}");
    }
    assert_eq!(
        probe.front_doubled_frames, 4,
        "каждый из 4 кадров фронталки записан дважды, дубль — второй картинкой того же шага: {probe:?}"
    );
    let composes = log.lock().expect("log").composes_recorded.clone();
    assert!(
        composes.iter().all(|compose| compose.blur_radius_px > 0.0),
        "проход переноса — только размытые заполнители паузы, живых кадров среди них нет: {composes:?}"
    );
    assert!(
        !composes.is_empty(),
        "заполнители паузы записывались (иначе сценарий не дошёл до паузы)"
    );
    let presented = log.lock().expect("log").presented.clone();
    assert!(
        presented
            .windows(2)
            .all(|pair| pair[1].0 == pair[0].0 + 1 && pair[1].1 > pair[0].1),
        "метки кодера строго растут через оба переворота: {presented:?}"
    );
    // Дубль стоит ровно на период файла позже кадра: таких пар метки даёт каждый кадр фронталки.
    let doubled_pairs = presented
        .windows(2)
        .filter(|pair| pair[1].1 - pair[0].1 == FILE_PERIOD_NS)
        .count();
    assert!(
        doubled_pairs >= 4,
        "не менее 4 пар «кадр → дубль» с шагом в период файла: {presented:?}"
    );

    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    let counters = stream.counters();
    assert_eq!(counters.leaked_leases, 0, "{counters:?}");
    assert_no_validation_errors(backend.context());
    let held = held.lock().expect("журнал ограничителя").clone();
    assert_eq!(held.held_now, 0, "ни одна захваченная картинка не потеряна: {held:?}");
}

/// Умеет ли подставной кодер на этой поверхности писать прямо (иначе сценарий проверять нечем).
fn sink_supports_direct(sink: &InspectingHeadlessSink) -> bool {
    use render_loop::vulkan_backend::VideoProbeSinkBackend as _;
    sink.supports_direct_write()
}
