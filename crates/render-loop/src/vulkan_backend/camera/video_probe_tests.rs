use super::*;

struct FakeSink {
    color_mode: VideoProbeColorMode,
    extent: VideoProbeTargetExtent,
}

impl VideoProbeSinkBackend for FakeSink {
    fn color_mode(&self) -> VideoProbeColorMode {
        self.color_mode
    }

    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.extent
    }

    fn display_timing_supported(&self) -> bool {
        true
    }

    fn acquire_nonblocking(&mut self, _frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        Ok(VideoEncoderAcquire::Busy)
    }

    fn record_compose(
        &mut self,
        _command_buffer: vk::CommandBuffer,
        _acquired: AcquiredEncoderImage,
        _source: SampledImageView,
        _source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        Ok(())
    }

    fn collect_slot(&mut self, _frame_slot: usize) -> Result<(), GpuError> {
        Ok(())
    }

    fn queue_present(
        &mut self,
        _acquired: AcquiredEncoderImage,
        _present_id: u32,
        _sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        Ok(())
    }

    fn mark_acquire_tainted(&mut self) {}

    fn detach(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn new_fake_sink() -> Box<dyn VideoProbeSinkBackend> {
    Box::new(FakeSink {
        color_mode: VideoProbeColorMode::Sdr8,
        extent: VideoProbeTargetExtent {
            width: 1280,
            height: 720,
        },
    })
}

#[test]
fn pause_and_resume_validate_state_and_monotonic_offset() {
    let mut ctrl = VideoProbeController::default();
    let mut stats = ViewfinderStats::new(16);

    // Без подключённого приёмника Pause и Resume отвергаются.
    assert!(matches!(
        ctrl.pause(&mut stats),
        VideoProbeCommandOutcome::Rejected { .. }
    ));
    assert!(matches!(
        ctrl.resume(100, &mut stats),
        VideoProbeCommandOutcome::Rejected { .. }
    ));

    assert_eq!(
        ctrl.attach_sink(new_fake_sink(), None, &mut stats),
        VideoProbeCommandOutcome::Applied
    );
    assert!(ctrl.is_ready());

    // Resume без паузы отвергается.
    assert!(matches!(
        ctrl.resume(100, &mut stats),
        VideoProbeCommandOutcome::Rejected { .. }
    ));

    // Pause переводит контроллер в неактивное состояние, не считая пропуски.
    assert_eq!(ctrl.pause(&mut stats), VideoProbeCommandOutcome::Applied);
    assert!(!ctrl.is_ready());
    ctrl.note_camera_frame_arrival(4, &mut stats);
    ctrl.note_render_not_live(Some(1_000_000), Some(2), &mut stats);
    let diag = stats.video_probe_mut().snapshot();
    assert!(diag.paused);
    assert_eq!(diag.drops_camera_lost, 0);
    assert_eq!(diag.drops_render_not_live, 0);

    // Повторная пауза отвергается.
    assert!(matches!(
        ctrl.pause(&mut stats),
        VideoProbeCommandOutcome::Rejected { .. }
    ));

    // Resume с положительным сдвигом восстанавливает готовность; уменьшение сдвига дальше запрещено.
    assert_eq!(ctrl.resume(500_000, &mut stats), VideoProbeCommandOutcome::Applied);
    assert!(ctrl.is_ready());
    assert_eq!(ctrl.pause(&mut stats), VideoProbeCommandOutcome::Applied);
    assert!(matches!(
        ctrl.resume(400_000, &mut stats),
        VideoProbeCommandOutcome::Rejected { .. }
    ));
    assert_eq!(ctrl.resume(900_000, &mut stats), VideoProbeCommandOutcome::Applied);
    let diag = stats.video_probe_mut().snapshot();
    assert!(!diag.paused);
    assert_eq!(diag.paused_offset_ns, 900_000);
}
