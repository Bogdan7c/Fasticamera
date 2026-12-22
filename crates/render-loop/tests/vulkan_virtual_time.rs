//! Бэкенд на часах порта (настоящий Vulkan, headless): сроки камеры и позднего захвата идут по выданным часам, а не
//! по настоящим. Часы теста стоят, пока тест их не сдвинет.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, reason = "тест: падение и есть сигнал о провале")]

mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::time::Duration;

use gpu_vulkan::device::DeviceProfile;
use raw_frame_stream::{RawFrameStreamConfig, VideoQueueDemand, ViewfinderPacing};
use render_loop::backend::{DisplayBackend, FrameLatchPlan, LatchWaitResult};
use render_loop::config::{LateLatchMode, RenderLoopConfig};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::TimeSource;
use shell_contract::time_source::fake::ManualTimeSource;
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer_frame_only, timing};

/// Срок ожидания метаданных кадра в тесте: короткий, чтобы настоящий сон заведомо его превышал.
const PAIRING_TIMEOUT_MS: u32 = 20;

fn manual_time() -> std::sync::Arc<ManualTimeSource> {
    ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0))
}

/// Кадр без метаданных отпускается по сроку ЧАСОВ ПОРТА: настоящее время сколько угодно больше срока кадр не
/// отпускает, сдвиг часов порта на срок — отпускает.
#[test]
fn a_frame_without_metadata_expires_by_port_time() {
    let stream_config = RawFrameStreamConfig {
        pairing_timeout_ms: PAIRING_TIMEOUT_MS,
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_queue_demand: VideoQueueDemand::VideoDepth,
        ..RawFrameStreamConfig::default()
    };
    let Some(mut bench) =
        ViewfinderBench::start_with_stream_config(&RenderLoopConfig::default(), neutral_gray(), 1, stream_config)
    else {
        return;
    };
    let time = manual_time();
    bench.reattach_with_time(time.clone());
    offer_frame_only(
        &bench.stream,
        bench.epoch,
        frame_timestamp(0),
        &bench.returned,
        time.instant(),
    );

    let timeout = Duration::from_millis(u64::from(PAIRING_TIMEOUT_MS));
    std::thread::sleep(timeout * 3);
    bench.present_one_recompose_frame();
    bench.present_one_recompose_frame();
    assert_eq!(
        bench.stream.counters().frames_missing_meta_timeout,
        0,
        "часы порта стоят"
    );

    time.advance(timeout);
    bench.present_one_recompose_frame();
    assert_eq!(
        bench.stream.counters().frames_missing_meta_timeout,
        1,
        "срок по порту вышел"
    );
    bench.finish();
}

/// Поздний захват кадра камеры ждёт по часам порта: на стоящих часах цель «впереди» не наступает, и бэкенд уходит
/// по пределу настоящего времени. По настоящим часам та же цель давно прошла бы, и ждать было бы нечего.
#[test]
fn the_late_latch_waits_on_port_time_and_gives_up_on_a_standing_clock() {
    let Some(mut bench) = ViewfinderBench::start(&RenderLoopConfig::default(), neutral_gray(), 2) else {
        return;
    };
    let time = manual_time();
    bench.reattach_with_time(time.clone());
    bench.show_next_frame();

    let mut frame = timing(100);
    frame.target.latch = FrameLatchPlan {
        latch_at: MonotonicNanos::from_nanos(time.monotonic().expect("часы").as_nanos() + 2_000_000),
        spin_window: Duration::from_micros(500),
        max_wait: Duration::from_millis(20),
        mode: LateLatchMode::BeforeCameraPoll,
    };
    vulkan_support::repeat_pass_while_previous_screen_frame_is_pending(&mut bench.backend, |backend| {
        backend.render_and_present(frame)
    });
    let measured = bench.backend.take_frame_cpu_timing().expect("замер кадра");
    assert_eq!(measured.latch_result, LatchWaitResult::RefusedBeyondBudget);
    assert!(
        measured.latch_wait >= Duration::from_millis(20),
        "{:?}",
        measured.latch_wait
    );
    bench.finish();
}

/// Желаемое время показа на ПК до драйвера не доходит: профили ПК не включают `VK_GOOGLE_display_timing`, а без него
/// `presentTimes` к показу не прикладывается. Появится расширение на ПК — время сцены отдавать ему будет нельзя.
#[test]
fn desktop_profiles_never_hand_a_desired_present_time_to_the_driver() {
    for profile in [DeviceProfile::HeadlessPresentation, DeviceProfile::WaylandPresentation] {
        let extensions = profile.device_extensions();
        let mut enabled = extensions.required.iter().chain(&extensions.optional);
        assert!(
            !enabled.any(|&name| name == ash::google::display_timing::NAME),
            "{profile:?}"
        );
    }
}
