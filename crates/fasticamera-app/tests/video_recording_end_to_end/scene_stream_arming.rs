//! Взвод видео и тумблер «RAW Scene» (sim-04, P7b): поток нужного режима, собранный без чтения кадров процессором,
//! пересобирается при взводе, а потребность пула, поставленная взводом, вступает в силу на пересобранном потоке.
//! Камера настоящая (движок на подставном бэкенде), порт потоков сцены подставлен.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use camera_core::CameraHandle;
use fasticamera::scene_platform::{EnsureOutcome, RawSceneStreamPort, ReconcileOutcome};
use fasticamera::video_recording::{
    ArmOutcome, ArmingTiming, CameraSetup, PhotoStreamRate, PoolDemandEffect, VideoPoolPlan,
};
use settings_contract::RawSceneSwitch;
use video_contract::{StabilizationMode, VideoFps};
use video_stabilization::{StabilizationLatencyBudgets, VideoOrientationHint};

use super::arm_rig::{ArmRig, configure_count, video_arm_request_at};

/// Порт потоков сцены: «собран не так» — пока не пересобрали; пересборка — настоящая команда движку камеры.
struct MismatchedStream {
    handle: CameraHandle,
    control: Arc<camera_core::fake::FakeBackendControl>,
    ensure_calls: AtomicUsize,
    rebuild: bool,
}

impl RawSceneStreamPort for MismatchedStream {
    fn set_wanted(&self, _switch: RawSceneSwitch) {}

    fn reconcile(&self) -> ReconcileOutcome {
        ReconcileOutcome::AlreadyMatches
    }

    fn ensure_matches(&self) -> EnsureOutcome {
        self.ensure_calls.fetch_add(1, Ordering::SeqCst);
        if !self.rebuild {
            return EnsureOutcome::AlreadyMatches;
        }
        let before = configure_count(&self.control);
        self.handle.restart_stream().expect("команда принята очередью");
        let deadline = Instant::now() + Duration::from_secs(3);
        while configure_count(&self.control) == before {
            assert!(Instant::now() < deadline, "движок не пересобрал сессию");
            std::thread::sleep(Duration::from_millis(5));
        }
        EnsureOutcome::Rebuilt
    }
}

fn rig_with_a_stream_too_small_for_the_armed_path() -> ArmRig {
    // Поток фото создан без запаса look-ahead, а режим 4K30 на нём совпадает: без пересборки пул мал (см. `pool_demand`).
    let plan = VideoPoolPlan::new(StabilizationLatencyBudgets::DEFAULT, PhotoStreamRate::MatchesNoFileRate);
    ArmRig::start_on_photo_stream(VideoFps::Fps30, plan, ArmingTiming::default())
}

fn request() -> fasticamera::video_recording::VideoArmRequest {
    video_arm_request_at(
        VideoFps::Fps30,
        StabilizationMode::Standard,
        CameraSetup::VideoMode,
        VideoOrientationHint::Portrait90,
    )
}

#[test]
fn arming_rebuilds_a_matching_stream_for_the_scene_toggle_and_the_pool_demand_takes_effect() {
    let mut rig = rig_with_a_stream_too_small_for_the_armed_path();
    let port = Arc::new(MismatchedStream {
        handle: rig.handle.clone(),
        control: Arc::clone(&rig.control),
        ensure_calls: AtomicUsize::new(0),
        rebuild: true,
    });
    rig.recorder = rig.recorder.with_scene_stream(port.clone());
    let configures_before = rig.configures();

    let outcome = rig.recorder.arm_preview(&request()).expect("взвод");

    assert_eq!(outcome, ArmOutcome::Armed);
    assert_eq!(
        port.ensure_calls.load(Ordering::SeqCst),
        1,
        "взвод спросил порт один раз"
    );
    assert_eq!(rig.configures(), configures_before + 1, "поток пересобран ровно раз");
    let needed = rig.recorder.armed_spec().expect("взведено").pool_demand();
    let latched = rig.pool.latched_by_current_stream();
    assert_eq!(
        latched,
        rig.pool.pending(),
        "пересобранный поток застал потребность пула, поставленную взводом"
    );
    assert!(
        latched.look_ahead_frames >= needed.look_ahead_frames,
        "и её хватает записи"
    );
    assert_eq!(rig.recorder.preview_pool_demand_effect(), PoolDemandEffect::InEffect);
}

#[test]
fn a_stream_that_already_matches_the_toggle_is_left_alone_by_arming() {
    let mut rig = rig_with_a_stream_too_small_for_the_armed_path();
    let port = Arc::new(MismatchedStream {
        handle: rig.handle.clone(),
        control: Arc::clone(&rig.control),
        ensure_calls: AtomicUsize::new(0),
        rebuild: false,
    });
    rig.recorder = rig.recorder.with_scene_stream(port.clone());
    let configures_before = rig.configures();

    let outcome = rig.recorder.arm_preview(&request()).expect("взвод");

    assert_eq!(outcome, ArmOutcome::Armed);
    assert_eq!(port.ensure_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        rig.configures(),
        configures_before,
        "перезапуска нет: поведение как без сцены"
    );
    assert!(matches!(
        rig.recorder.preview_pool_demand_effect(),
        PoolDemandEffect::NotInEffectYet { .. }
    ));
}
