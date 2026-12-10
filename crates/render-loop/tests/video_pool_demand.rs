//! Потребность пула кадров камеры при записи (FixB2 #6): из взведённой спецификации выводятся look-ahead
//! стабилизатора и шаги видео в полёте, а не берутся из глобального конфига «на глаз».

use raw_frame_stream::VideoPoolDemand;
use render_loop::viewfinder::{
    DualCamArm, StabilizationMarginCells, StabilizationRequest, VIDEO_STEP_SLOTS, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoProbeTargetExtent, VideoStabilizationAttachConfig,
};
use video_contract::{VideoFps, VideoSourceFrame};

fn spec_with(stabilization: StabilizationRequest) -> VideoArmSpec {
    VideoArmSpec {
        target_extent: VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        },
        source_frame: VideoSourceFrame::MatchesFile,
        fps: VideoFps::Fps60,
        color_mode: VideoProbeColorMode::Sdr8,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization,
        dual_cam: DualCamArm::Off,
        framing: video_stabilization::FramingPolicy::FullFieldOfView,
    }
}

#[test]
fn armed_spec_demands_look_ahead_plus_the_step_slots_and_a_margin() {
    let stabilized = spec_with(StabilizationRequest::Active(VideoStabilizationAttachConfig {
        look_ahead_frames: 8,
        ..VideoStabilizationAttachConfig::default()
    }));
    assert_eq!(
        stabilized.pool_demand(),
        VideoPoolDemand {
            look_ahead_frames: 8,
            in_flight_frames: u32::try_from(VIDEO_STEP_SLOTS).expect("слоты") + 1,
            queue: raw_frame_stream::VideoQueueDemand::VideoDepth,
        }
    );
}

#[test]
fn recording_without_stabilization_still_demands_in_flight_frames_but_no_look_ahead() {
    // `EveryFrame` держит аренду кадра до GPU и без стабилизации: шаги в полёте нужны всегда, look-ahead — нет.
    let demand = spec_with(StabilizationRequest::Off).pool_demand();
    assert_eq!(demand.look_ahead_frames, 0);
    assert_eq!(demand.in_flight_frames, 4, "3 слота шагов + запас");
}

#[test]
fn twelve_look_ahead_frames_at_60fps_are_demanded_from_the_spec_and_fit_the_stream_limit() {
    let deepest = spec_with(StabilizationRequest::Active(VideoStabilizationAttachConfig {
        look_ahead_frames: 12,
        ..VideoStabilizationAttachConfig::default()
    }));
    let demand = deepest.pool_demand();
    assert_eq!(
        demand.look_ahead_frames, 12,
        "потребность берётся из глубины спецификации, не из потолка"
    );
    assert!(
        demand.look_ahead_frames <= raw_frame_stream::MAX_VIDEO_LOOK_AHEAD_FRAMES,
        "поток кадров принимает самую глубокую спецификацию"
    );
    // Потолок стабилизатора не выше того, что умеет держать пул: иначе взвод упирался бы в отказ потока кадров.
    assert!(
        u32::try_from(video_stabilization::MAX_LOOK_AHEAD_FRAMES).expect("потолок помещается в u32")
            <= raw_frame_stream::MAX_VIDEO_LOOK_AHEAD_FRAMES
    );

    let shallow = spec_with(StabilizationRequest::Active(VideoStabilizationAttachConfig {
        look_ahead_frames: 4,
        ..VideoStabilizationAttachConfig::default()
    }));
    assert_eq!(
        shallow.pool_demand().look_ahead_frames,
        4,
        "мелкий взвод не платит за потолок"
    );
}

#[test]
fn every_armed_spec_demands_the_deep_video_queue_so_a_busy_encoder_does_not_lose_frames() {
    // Очередь видеопути глубже фото-очереди: кадр переживает ожидание картинки кодера (см. `image_reservation`).
    let stabilized = spec_with(StabilizationRequest::Active(VideoStabilizationAttachConfig {
        look_ahead_frames: 8,
        ..VideoStabilizationAttachConfig::default()
    }));
    for spec in [spec_with(StabilizationRequest::Off), stabilized] {
        assert_eq!(spec.pool_demand().queue, raw_frame_stream::VideoQueueDemand::VideoDepth);
    }
}
