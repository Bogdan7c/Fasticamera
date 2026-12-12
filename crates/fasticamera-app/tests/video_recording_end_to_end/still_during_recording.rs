//! Фото во время записи после паузы и возобновления: файл фото сохранён, запись не прервана; отказ рендера
//! доходит до приложения причиной (а не «таймаутом») и не ломает ни запись, ни следующее фото.
//!
//! Корень телефонного отказа 09.12 (рендер молча не двигал задание видеофото) закреплён GPU-тестами
//! `render-loop/tests/vulkan_video_still_recording.rs`; здесь — то, что видит приложение по этому контракту.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use fasticamera::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use render_loop::viewfinder::{VideoProbeCommand, VideoStillKind};
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use video_contract::{
    AudioRecordingConfig, BitratePreset, LowSpaceWarningThreshold, RecordingState, StorageDestination, VideoCodec,
    VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    resolve_video_profile,
};
use video_output::ClockPort;

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, FakeStillPlatform, RecordingPlatformBridge};
use super::{ProductVideoRecorder, VideoStillFormatChoice, VideoStillPlatformServices, VideoStopOutcome};

const REFUSAL: &str = "живой видеокадр ISP ещё не готов";
const STILL_ANSWER_WAIT: Duration = Duration::from_secs(2);

/// Рендер, который первые `refusals` запросов видеофото отклоняет с причиной, остальное отдаёт обычному фейку.
struct RefusingStillRender {
    inner: Arc<FakeRender>,
    refusals: AtomicU32,
}

impl RenderControl for RefusingStillRender {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery {
        self.inner.adjust(adjustment)
    }

    fn ui_overlay(&self, command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        self.inner.ui_overlay(command)
    }

    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        if let VideoProbeCommand::CaptureVideoStill(request) = command {
            let still_left = self
                .refusals
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
                .is_ok();
            if still_left {
                let _ = request.responder.send(Err(REFUSAL.to_owned()));
                return ControlDelivery::Delivered;
            }
            return self.inner.video_probe(VideoProbeCommand::CaptureVideoStill(request));
        }
        self.inner.video_probe(command)
    }
}

pub(super) struct Rig {
    pub(super) recorder: ProductVideoRecorder,
    pub(super) clock: Arc<FakeClock>,
    still_platform: Arc<FakeStillPlatform>,
    pub(super) fake_render: Arc<FakeRender>,
}

fn recording_rig(refusals: u32) -> Rig {
    recording_rig_journaled(refusals, fasticamera::flight_recorder::RecordingJournal::off())
}

/// Стенд записи с фото; `journal` — журнал записи («чёрный ящик»), подключённый ДО старта.
pub(super) fn recording_rig_journaled(refusals: u32, journal: fasticamera::flight_recorder::RecordingJournal) -> Rig {
    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let fake_render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let render: Arc<dyn RenderControl> = Arc::new(RefusingStillRender {
        inner: Arc::clone(&fake_render),
        refusals: AtomicU32::new(refusals),
    });
    let still_platform = Arc::new(FakeStillPlatform::new());
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let mut recorder = ProductVideoRecorder::new(
        bridge,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        render,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_still_services(VideoStillPlatformServices {
        media_store: Arc::clone(&still_platform) as Arc<_>,
        heif: Arc::clone(&still_platform) as Arc<_>,
        jpeg: Arc::clone(&still_platform) as Arc<_>,
    })
    .with_recording_journal(journal);
    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .unwrap();
    Rig {
        recorder,
        clock,
        still_platform,
        fake_render,
    }
}

pub(super) fn pause_and_resume(rig: &mut Rig) {
    rig.clock.advance_ms(700);
    rig.recorder.pause().unwrap();
    assert_eq!(rig.recorder.recording_state(), RecordingState::Paused);
    rig.clock.advance_ms(450);
    rig.recorder.resume().unwrap();
    assert_eq!(rig.recorder.recording_state(), RecordingState::Recording);
}

#[test]
fn a_heif_still_after_pause_and_resume_is_saved_while_the_recording_keeps_running() {
    let mut rig = recording_rig(0);
    pause_and_resume(&mut rig);

    let saved = rig
        .recorder
        .trigger_video_still(VideoStillFormatChoice::Heif)
        .unwrap()
        .recv_timeout(STILL_ANSWER_WAIT)
        .expect("рабочий поток обязан ответить")
        .expect("фото сохранено");
    assert_eq!(saved.kind, VideoStillKind::Heif);
    assert_eq!(*rig.still_platform.published.lock().unwrap(), vec![saved.uri.clone()]);
    assert_eq!(
        rig.recorder.recording_state(),
        RecordingState::Recording,
        "фото не останавливает запись"
    );
    assert!(
        rig.fake_render
            .log
            .events()
            .iter()
            .any(|event| event == "render:capture_still"),
        "команда видеофото дошла до рендера"
    );

    let outcome = rig
        .recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            rig.fake_render.as_ref(),
            Duration::from_secs(5),
        )
        .unwrap();
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)), "{outcome:?}");
}

#[test]
fn a_refused_still_reports_the_render_reason_and_the_next_still_still_works() {
    let mut rig = recording_rig(1);
    pause_and_resume(&mut rig);

    let refused = rig
        .recorder
        .trigger_video_still(VideoStillFormatChoice::Jpeg)
        .unwrap()
        .recv_timeout(STILL_ANSWER_WAIT)
        .expect("отказ приходит ответом, а не молчанием");
    assert_eq!(refused.unwrap_err(), REFUSAL);
    assert!(
        rig.still_platform.published.lock().unwrap().is_empty(),
        "при отказе файла фото нет"
    );
    assert_eq!(
        rig.recorder.recording_state(),
        RecordingState::Recording,
        "отказ фото не рвёт запись"
    );

    let saved = rig
        .recorder
        .trigger_video_still(VideoStillFormatChoice::Jpeg)
        .unwrap()
        .recv_timeout(STILL_ANSWER_WAIT)
        .unwrap()
        .expect("второе фото сохранено");
    assert_eq!(saved.kind, VideoStillKind::Jpeg);
    assert_eq!(rig.still_platform.published.lock().unwrap().len(), 1);
}
