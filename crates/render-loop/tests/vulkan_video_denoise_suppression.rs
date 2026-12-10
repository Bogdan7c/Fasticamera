//! Подавление `SuppressibleGpuWork::ViewfinderDenoise` действует и на шаг ВИДЕО (сессия video 11a): шаг в контексте
//! `Video4k60` берёт режим и политику шумодава из тех же настроек, что и видоискатель, поэтому отдельного вида
//! «шумодав видео» для замера «с шумодавом / без» не нужно. Проверяется на настоящем бэкенде (RADV, headless) по
//! счётчику сложенных кадров: без подавления шумодав видео складывает кадры, с подавлением — нет, а эффективный
//! режим становится `Off`.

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

use std::sync::Arc;

use camera_contract::geometry::SensorOrientation;
use lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::config::ViewfinderDenoiseMode;
use render_loop::viewfinder::{
    GpuWorkSuppression, SuppressibleGpuWork, VideoDenoiseProfile, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeTargetExtent, ViewfinderCommand, ViewfinderCommandOutcome,
};
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Настоящий 4K: контекст шумодава видео выбирается по размеру цели и частоте кадров.
const UHD_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: 3840,
    height: 2160,
};
const FRAMES: usize = 8;

/// Гоняет `FRAMES` кадров видео 4K60 и возвращает `(режим шумодава, сложенных кадров, профиль шумодава видео)`.
fn run_video_4k60(suppress_denoise: bool) -> Option<(ViewfinderDenoiseMode, u64, Option<VideoDenoiseProfile>)> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let motion = denoise_rig::FakeMotionSource::new(true);
    let mut backend = headless_camera_backend_with_white_or_skip(
        &render_config(),
        stream.viewfinder(),
        Box::new(|ctx| Ok(Box::new(BullseyeImporter::new(ctx.clone())))),
        held_white(MANUAL_KELVIN),
    )?;
    backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let epoch = stream.producer().begin_stream(passport).epoch;
    let returned = Arc::new(Returned::default());

    let (sink, _log) = RecordingSink::new(backend.context(), UHD_EXTENT, Vec::new());
    let spec = arm_spec(
        UHD_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    arm_and_attach_sink(&mut backend, spec, Box::new(sink), START_AT_ANY_FRAME);
    if suppress_denoise {
        let mask = GpuWorkSuppression::NONE.suppressing(SuppressibleGpuWork::ViewfinderDenoise);
        assert!(matches!(
            backend.apply_viewfinder_command(ViewfinderCommand::SuppressGpuWork(mask)),
            ViewfinderCommandOutcome::Applied
        ));
    }

    let mut now_ns = GRAY_TS;
    for index in 0..FRAMES {
        now_ns += 16_666_667;
        motion.push_zero_gyro_up_to(now_ns);
        offer_with_noise(
            &stream,
            epoch,
            now_ns,
            i64::try_from(index).expect("index") + 1,
            &returned,
        );
        assert_presented_or_skipped(backend.render_with_video_steps(timing_at(index as u64, now_ns)));
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    for index in FRAMES..FRAMES + 6 {
        assert_presented_or_skipped(backend.render_with_video_steps(timing_at(index as u64, now_ns)));
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let viewfinder = backend.diagnostics().viewfinder.expect("vf");
    let outcome = (
        viewfinder.denoise.effective_mode,
        viewfinder.denoise.frames_folded,
        viewfinder.video_probe.video_denoise_profile,
    );
    assert!(
        viewfinder.video_probe.frames_composed > 0,
        "кадры дошли до кодера: {:?}",
        viewfinder.video_probe
    );
    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
    Some(outcome)
}

#[test]
fn viewfinder_denoise_suppression_switches_off_the_denoise_of_the_4k60_video_step() {
    let Some((mode_on, folded_on, profile_on)) = run_video_4k60(false) else {
        return;
    };
    let Some((mode_off, folded_off, profile_off)) = run_video_4k60(true) else {
        return;
    };
    // Обе прогонки идут в контексте 4K60 — иначе сравнение ничего не доказывало бы про видео.
    assert_eq!(profile_on, Some(VideoDenoiseProfile::Video4k60));
    assert_eq!(profile_off, Some(VideoDenoiseProfile::Video4k60));
    // Без подавления шумодав видео работает и складывает кадры.
    assert_ne!(mode_on, ViewfinderDenoiseMode::Off);
    assert!(folded_on >= 3, "шумодав видео 4K60 складывает кадры: {folded_on}");
    // С подавлением: эффективный режим Off и ни одного сложенного кадра.
    assert_eq!(mode_off, ViewfinderDenoiseMode::Off);
    assert_eq!(folded_off, 0, "подавленный шумодав видео не складывает кадры");
}
