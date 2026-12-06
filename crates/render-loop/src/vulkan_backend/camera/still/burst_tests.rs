//! Тесты авто-детектора быстрой серии (`StillBurst`, `DN120`) и ручных слоёв `Manual` (`DN113`) в `StillEngine`.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::fixtures::camera_id;
use camera_contract::flash::{FlashFramePlan, FlashModeEcho, FlashResult, FlashShare, FlashShotId, FlashState};
use denoise_model::{FusedSpatialMode, LayerState};
use noise_model::{CameraNoiseCurve, ChannelNoise, DeviceIdentity, DeviceNoiseTable, IsoPoint, TableProvenance};
use still_contract::denoise::{
    DngOutputMode, StillDenoiseAlignment, StillDenoiseLayerToggle, StillDenoiseMode, StillDenoisePlan,
    StillDenoisePolicy, StillRunupOutcome, StillRunupSkipReason,
};
use still_contract::develop::{DevelopEvent, PrimaryTarget, PrimaryTargetOffer};
use still_contract::plan::{FrameSelection, PrimaryFormat, RawOutput, StillId, StillOutputs, StillPlan};

use super::feed::StillFeedRecorder;
use super::test_support::{EngineRig, MAIN, StreamRig, engine_rig, ms, plan};
use crate::backend::PastPresentation;
use crate::config::StillDevelopConfig;
use crate::still::StillCommandOutcome;

fn test_noise_table() -> Arc<DeviceNoiseTable> {
    let ch = ChannelNoise { shot: 1e-4, read: 1e-6 };
    let curve = CameraNoiseCurve::new(
        camera_id(MAIN),
        vec![
            IsoPoint {
                iso: 100,
                channels: [ch; 4],
            },
            IsoPoint {
                iso: 6400,
                channels: [ch; 4],
            },
        ],
    )
    .expect("кривая шума валидна");
    Arc::new(
        DeviceNoiseTable::new(
            DeviceIdentity {
                manufacturer: "OnePlus".to_owned(),
                model: "CPH2447".to_owned(),
            },
            TableProvenance {
                tool: "test".to_owned(),
                session: "10c".to_owned(),
                measured_on: "2026-12-06".to_owned(),
                series: vec!["synthetic".to_owned()],
                gate_tolerance: 0.25,
            },
            vec![curve],
        )
        .expect("таблица шума валидна"),
    )
}

fn rig_with_frames(count: usize) -> (EngineRig, Vec<SensorTimestamp>) {
    let mut stream = StreamRig::with_ring(MAIN);
    let frames = stream.offer_many(count);
    let mut rig = engine_rig(StillDevelopConfig::default(), stream);
    rig.engine.set_denoise_noise_table(Some(test_noise_table()));
    let feed = rig.stream.feed_for(&frames, 0);
    rig.engine.ingest_feed(feed);
    let timings: Vec<PastPresentation> = (0..count)
        .map(|index| PastPresentation {
            present_id: index as u32,
            frame_index: index as u64,
            actual_present: ms(10 * index as i64),
        })
        .collect();
    rig.engine.ingest_presentations(&timings);
    (rig, frames)
}

fn auto_plan(id: u64, press_ms: i64, mode: StillDenoiseMode) -> StillPlan {
    StillPlan {
        outputs: StillOutputs {
            primary: PrimaryFormat::Jpeg,
            raw: RawOutput::Skip,
            dng_mode: DngOutputMode::Untouched,
            ..Default::default()
        },
        denoise: StillDenoisePlan {
            mode,
            alignment: StillDenoiseAlignment::GyroAndImage,
            policy: StillDenoisePolicy::Auto,
            ..Default::default()
        },
        ..plan(id, press_ms)
    }
}

fn run_until_done(rig: &mut EngineRig, id: StillId, sink: &super::test_support::Sink) -> Vec<DevelopEvent> {
    for _ in 0..32 {
        rig.engine.advance();
        if matches!(
            rig.engine
                .apply_command(crate::still::StillCommand::Target(PrimaryTargetOffer::Ready {
                    id,
                    target: PrimaryTarget::Readback,
                })),
            StillCommandOutcome::Accepted
        ) {
            for _ in 0..16 {
                rig.engine.advance();
            }
            break;
        }
        rig.clock.advance(Duration::from_millis(5));
    }
    sink.take()
}

fn secured_runup(events: &[DevelopEvent]) -> StillRunupOutcome {
    events
        .iter()
        .find_map(|event| match event {
            DevelopEvent::Secured { facts, .. } => Some(facts.runup),
            _ => None,
        })
        .expect("ожидали событие Secured")
}

#[test]
fn single_shot_uses_full_runup_and_does_not_trigger_burst_bypass() {
    let (mut rig, _) = rig_with_frames(7);
    let sink = rig.begin(auto_plan(1, 55, StillDenoiseMode::Bilateral5x5));
    assert!(!rig.engine.take_burst_viewfinder_bypass());

    let events = run_until_done(&mut rig, StillId(1), &sink);
    assert_eq!(secured_runup(&events), StillRunupOutcome::Full { frames_used: 4 });
    assert_eq!(rig.engine.diagnostics().denoise.runup_skipped_burst, 0);
}

#[test]
fn overlapping_shot_triggers_still_burst_zero_runup_and_viewfinder_bypass() {
    let (mut rig, _) = rig_with_frames(8);
    let sink1 = rig.begin(auto_plan(1, 55, StillDenoiseMode::Bilateral5x5));
    assert!(!rig.engine.take_burst_viewfinder_bypass());

    // 2-й снимок приходит, пока 1-й ещё в очереди (`StillBurst`).
    rig.clock.advance(Duration::from_millis(400));
    let sink2 = rig.begin(auto_plan(2, 65, StillDenoiseMode::Bilateral5x5));
    assert!(
        rig.engine.take_burst_viewfinder_bypass(),
        "повторное нажатие в очереди должно поставить видоискатель в BurstBypass"
    );

    let events1 = run_until_done(&mut rig, StillId(1), &sink1);
    let events2 = run_until_done(&mut rig, StillId(2), &sink2);
    assert_eq!(secured_runup(&events1), StillRunupOutcome::Full { frames_used: 4 });
    assert_eq!(
        secured_runup(&events2),
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::BurstMode
        }
    );
    assert_eq!(rig.engine.diagnostics().denoise.runup_skipped_burst, 1);

    let gpu = rig.gpu.lock().unwrap();
    // 5 шагов для 1-го снимка (4 разбега + 1 финал), 1 шаг для 2-го (сжат до HotPixels + Spatial).
    assert_eq!(gpu.denoise_layers.len(), 6);
    let burst_layers = gpu.denoise_layers[5];
    assert_eq!(burst_layers.hot_pixels, LayerState::Enabled);
    assert_eq!(burst_layers.temporal, LayerState::Disabled);
    assert_eq!(burst_layers.alignment, LayerState::Disabled);
    assert_eq!(burst_layers.spatial, FusedSpatialMode::Bilateral5x5);
}

#[test]
fn rapid_follow_up_within_window_triggers_burst_and_cooldown_restores_still_single() {
    let (mut rig, _) = rig_with_frames(8);
    let sink1 = rig.begin(auto_plan(1, 55, StillDenoiseMode::Bilateral5x5));
    let events1 = run_until_done(&mut rig, StillId(1), &sink1);
    assert_eq!(secured_runup(&events1), StillRunupOutcome::Full { frames_used: 4 });

    // `run_until_done` продвигает часы всего на несколько шагов (< 350 мс) — второй снимок попадает в окно серии.
    let sink2 = rig.begin(auto_plan(2, 55, StillDenoiseMode::Bilateral5x5));
    assert!(rig.engine.take_burst_viewfinder_bypass());
    let events2 = run_until_done(&mut rig, StillId(2), &sink2);
    assert_eq!(
        secured_runup(&events2),
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::BurstMode
        }
    );

    // После паузы > burst_window_ms (350 мс) следующий снимок снова одиночный с полным разбегом.
    rig.clock.advance(Duration::from_millis(500));
    let sink3 = rig.begin(auto_plan(3, 55, StillDenoiseMode::Bilateral5x5));
    assert!(!rig.engine.take_burst_viewfinder_bypass());
    let events3 = run_until_done(&mut rig, StillId(3), &sink3);
    assert_eq!(secured_runup(&events3), StillRunupOutcome::Full { frames_used: 4 });
}

#[test]
fn flash_shot_is_exempt_and_manual_temporal_off_skips_predecessors() {
    let (mut rig, frames) = rig_with_frames(8);
    // Снимок 1 со вспышкой: не должен включать burst bypass.
    let shot = FlashShotId(9);
    let mut recorder = StillFeedRecorder::default();
    recorder.note_flash_plan(FlashFramePlan {
        shot,
        ambient_frame: *frames.last().unwrap(),
        led_white: WhiteBalanceSetting {
            temperature: ColorTemperature::from_kelvin(5_500.0).expect("температура"),
            tint: Tint::from_duv(0.0).expect("оттенок"),
        },
        mid_gray_product: ExposureProduct::from_result(Duration::from_millis(10), 100).unwrap(),
        flash_share: FlashShare::new(0.6),
    });
    rig.engine.ingest_feed(recorder.take());
    let _flash_ts = rig.stream.offer_flash_still(
        shot.0,
        FlashResult {
            mode: Some(FlashModeEcho::Single),
            state: Some(FlashState::Fired),
        },
    );
    let mut flash_plan = auto_plan(10, 75, StillDenoiseMode::Bilateral5x5);
    flash_plan.selection = FrameSelection::FlashFrame { shot };
    let _flash_sink = rig.begin(flash_plan);
    assert!(!rig.engine.take_burst_viewfinder_bypass());

    // Вторая ручная запись: Manual с temporal=Off, несмотря на недавний предыдущий Begin.
    let manual_plan = StillPlan {
        outputs: StillOutputs {
            primary: PrimaryFormat::Jpeg,
            raw: RawOutput::Skip,
            dng_mode: DngOutputMode::Untouched,
            ..Default::default()
        },
        denoise: StillDenoisePlan {
            mode: StillDenoiseMode::ChromaOnlyHalfRes3x3,
            alignment: StillDenoiseAlignment::GyroAndImage,
            policy: StillDenoisePolicy::Manual,
            hot_pixels: StillDenoiseLayerToggle::On,
            temporal: StillDenoiseLayerToggle::Off,
            spatial: StillDenoiseLayerToggle::On,
            runup_frames: None,
            ..Default::default()
        },
        ..plan(11, 55)
    };
    let manual_sink = rig.begin(manual_plan);
    assert!(!rig.engine.take_burst_viewfinder_bypass());
    let events = run_until_done(&mut rig, StillId(11), &manual_sink);
    assert_eq!(
        secured_runup(&events),
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::TemporalLayerDisabled
        }
    );
    assert_eq!(rig.engine.diagnostics().denoise.runup_skipped_temporal_disabled, 1);

    let gpu = rig.gpu.lock().unwrap();
    let last_layers = *gpu.denoise_layers.last().expect("слои последнего шага");
    assert_eq!(last_layers.hot_pixels, LayerState::Enabled);
    assert_eq!(last_layers.temporal, LayerState::Disabled);
    assert_eq!(last_layers.alignment, LayerState::Disabled);
    assert_eq!(last_layers.spatial, FusedSpatialMode::ChromaOnlyHalfRes3x3);
}
