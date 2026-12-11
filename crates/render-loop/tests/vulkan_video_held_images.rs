//! Картинки кодера при ограничении телефона «одновременно держим одну» (пакет P2e, срочное): запись не должна
//! умирать после паузы, и ни одна захваченная картинка не должна теряться.
//!
//! На телефоне `minImageCount = 18` и выдано 18: приложение держит захваченной ровно одну картинку. Если шаг без
//! кадра файла (окно паузы, метку заняла фронталка, отказ шага) оставлял полученную до шага картинку «в резерве» на
//! полосе СВОЕГО слота, следующий шаг (другой слот, другая полоса) просил вторую картинку, получал `Busy` и ждал
//! вечно: кодер навсегда оставался без входа (`inputFps = 0`, `encoder_busy_frames` растёт). Headless RADV выдаёт
//! картинки без этого предела, поэтому стенд оборачивает кодер в `HeldImagesLimit` (`PHONE_HELD_IMAGES`).
//!
//! Проверяем результат: кадры после возобновления доходят до кодера, метки ровные, утёкших картинок ноль.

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
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, InspectLog, InspectingHeadlessSink, lens_catalog,
    offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::path_timing::ThroughChainReason;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, PausedOffset, RecordBoundary, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommand, VideoProbeCommandOutcome, ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderFraming,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VulkanDisplayBackend};
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::held_limit::{HeldImagesLimit, HeldImagesLog, PHONE_HELD_IMAGES};
use video_path_rig::{START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Шаг тика показа и кадров камеры 60 к/с.
const TICK_NS: i64 = 16_666_667;
/// Кадров до паузы.
const FRAMES_BEFORE_PAUSE: i64 = 10;
/// Кадров в окне паузы (камера их снимает, в файл они не идут).
const FRAMES_IN_PAUSE: i64 = 6;
/// Кадров после возобновления.
const FRAMES_AFTER_RESUME: i64 = 15;
/// Сколько кадров окна паузы приходят в рендер УЖЕ после команды возобновления (очередь отстаёт от нажатия кнопки):
/// на них резерв картинки делается, а кадр файла уже не получается.
const PAUSED_FRAMES_ARRIVING_AFTER_RESUME: i64 = 3;

/// Всё, что стенд снимает за прогон.
struct Outcome {
    presented: Vec<(u32, i64)>,
    held: HeldImagesLog,
    routes: render_loop::path_timing::EncoderRouteCounters,
}

/// Метка сенсора кадра `index`.
fn frame_ts(index: i64) -> i64 {
    GRAY_TS - 8_000_000 + index * TICK_NS
}

/// Запись с паузой: `held_limit` картинок одновременно, как у телефона.
fn run_pause_scenario(held_limit: usize) -> Option<Outcome> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let mut backend = headless_camera_backend_with_white_or_skip(
        &render_config(),
        stream.viewfinder(),
        Box::new(|ctx| Ok(Box::new(BullseyeImporter::new(ctx.clone())))),
        held_white(MANUAL_KELVIN),
    )?;
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 20), DISPLAY_SIZE)
        .expect("surface");
    let catalog = lens_catalog();
    let epoch = stream
        .producer()
        .begin_stream(Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90)))
        .epoch;
    let returned = Arc::new(Returned::default());
    let log = Arc::new(Mutex::new(InspectLog::default()));
    let inner = InspectingHeadlessSink::new(backend.context(), VIDEO_ENCODER_LANES, ENCODER_EXTENT, Arc::clone(&log))
        .with_direct_write();
    if !render_loop::vulkan_backend::VideoProbeSinkBackend::supports_direct_write(&inner) {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return None;
    }
    let (sink, held) = HeldImagesLimit::new(Box::new(inner), held_limit);
    arm_and_attach_sink(
        &mut backend,
        arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        ),
        Box::new(sink),
        START_AT_ANY_FRAME,
    );
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Zoom(ZoomFraming {
                aspect: CropAspect::LongToShort { long: 16, short: 9 },
                facing: LensFacing::Back,
                ratio: ZoomRatio::ONE,
                catalog,
            }),
            destination: FramingDestination::Configured,
        })),
        ViewfinderCommandOutcome::Applied
    );

    let mut sequence = 1_i64;
    let mut now_ns = GRAY_TS;
    let mut tick = 0_u64;
    let mut offer_and_render = |backend: &mut VulkanDisplayBackend, frame_index: i64| {
        offer_with_noise(&stream, epoch, frame_ts(frame_index), sequence, &returned);
        sequence += 1;
        now_ns += TICK_NS;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(tick, now_ns)));
        viewfinder_rig::flush_encoder_presents(backend, now_ns);
        tick += 1;
    };

    for index in 0..FRAMES_BEFORE_PAUSE {
        offer_and_render(&mut backend, index);
    }
    let pause_index = FRAMES_BEFORE_PAUSE;
    let resume_index = pause_index + FRAMES_IN_PAUSE;
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Pause {
            at: RecordBoundary::from_nanos(frame_ts(pause_index)),
        }),
        VideoProbeCommandOutcome::Applied
    );
    for index in pause_index..resume_index - PAUSED_FRAMES_ARRIVING_AFTER_RESUME {
        offer_and_render(&mut backend, index);
    }
    // Кнопка «продолжить» нажата, а последние кадры окна паузы ещё не дошли до рендера.
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Resume {
            at: RecordBoundary::from_nanos(frame_ts(resume_index)),
            paused_offset: PausedOffset::from_nanos(frame_ts(resume_index) - frame_ts(pause_index)),
        }),
        VideoProbeCommandOutcome::Applied
    );
    for index in resume_index - PAUSED_FRAMES_ARRIVING_AFTER_RESUME..resume_index + FRAMES_AFTER_RESUME {
        offer_and_render(&mut backend, index);
    }
    viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);

    let routes = backend.diagnostics().video_path_timing.encoder_routes;
    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
    let presented = log.lock().expect("журнал кодера").presented.clone();
    let held = held.lock().expect("журнал ограничителя").clone();
    Some(Outcome {
        presented,
        held,
        routes,
    })
}

#[test]
fn recording_continues_after_a_pause_when_the_phone_lets_the_app_hold_one_image() {
    let Some(outcome) = run_pause_scenario(PHONE_HELD_IMAGES) else {
        return;
    };
    let expected_frames = (FRAMES_BEFORE_PAUSE + FRAMES_AFTER_RESUME) as usize;
    assert_eq!(
        outcome.presented.len(),
        expected_frames,
        "в кодер дошли все кадры до паузы и все кадры после возобновления: {:?}",
        outcome.presented
    );
    assert!(
        outcome
            .presented
            .windows(2)
            .all(|pair| (pair[1].1 - pair[0].1 - TICK_NS).abs() <= 1),
        "метки файла ровные, паузы в них нет: {:?}",
        outcome.presented
    );
    assert_eq!(
        outcome.routes.direct, expected_frames as u64,
        "каждый кадр файла записан прямо, ни одного через копию, `no_reserved_image` нет: {:?}",
        outcome.routes
    );
    assert_eq!(outcome.routes.through_chain_for(ThroughChainReason::NoReservedImage), 0);
    assert_eq!(
        outcome.held.held_now, 0,
        "ни одна захваченная картинка не потеряна: {:?}",
        outcome.held
    );
    assert!(
        outcome.held.max_held <= PHONE_HELD_IMAGES,
        "предел телефона соблюдён: {:?}",
        outcome.held
    );
}
