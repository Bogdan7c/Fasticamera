//! Журнал через настоящий поток камеры: `CameraRuntime::spawn_with_journal` отдаёт приёмник движку на потоке
//! `fasticamera-camera`, и откат частоты потока оказывается в файле журнала.

use std::time::Duration;

use camera_contract::control::CaptureIntent;
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};

use super::*;
use crate::backend::{ConfigureFailure, UnsupportedStream};
use crate::fake::FakeBackendControl;
use crate::journal_test_support::{JournalProbe, records_with, started_path};
use crate::lens_wiring::LensWiring;

const WAIT: Duration = Duration::from_secs(10);

fn mode_4x3_at(fps: u32) -> StreamMode {
    StreamMode {
        raw_format: RawFormat::Raw10,
        readout: ReadoutAspect::FourByThree,
        frame_rate: TargetFrameRate::new(fps).expect("частота"),
    }
}

#[test]
fn the_engine_thread_writes_the_stream_degradation_into_the_journal_it_was_spawned_with() {
    let probe = JournalProbe::enabled();
    let path = started_path(probe.start_recording());
    let fake = FakeBackendControl::new();
    fake.push_configure_failure(ConfigureFailure::Unsupported(
        UnsupportedStream::FrameRateNotAchievable {
            requested: TargetFrameRate::new(60).expect("60 к/с"),
        },
    ));
    let config = CameraEngineConfig::default();
    let wiring = ThreeAWiring::vendor(&config.three_a);
    let (runtime, handle) = CameraRuntime::spawn_with_journal(
        config,
        AppPresence::Foreground,
        fake.factory(),
        wiring,
        LensWiring::new(camera_contract::zoom::LensIntentChannel::new()),
        probe.sink(),
        SystemTimeSource::shared(),
    )
    .expect("поток камеры запускается");

    handle
        .open(CameraTarget::Role(LensRole::Wide))
        .expect("команда принята");
    handle.configure(mode_4x3_at(60)).expect("команда принята");
    handle.start_streaming(CaptureIntent::Preview).expect("команда принята");
    handle
        .wait_until_status(WAIT, |status| status.state.name() == "streaming")
        .expect("после отката поток идёт");
    assert_eq!(runtime.shutdown(WAIT), ShutdownReport::Stopped);

    let lines = probe.finish(&path);
    let degraded = records_with(&lines, "event", "event", "stream_degraded");
    assert_eq!(degraded.len(), 1, "{lines:?}");
    assert_eq!(degraded[0]["reason"], "frame_rate_not_achievable");
}
