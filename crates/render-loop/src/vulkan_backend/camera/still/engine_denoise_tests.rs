//! Тесты протокола шумодава и разбега снимка в `StillEngine` на настоящем кольце и `FakeGpu`.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::fixtures::camera_id;
use camera_contract::flash::{FlashFramePlan, FlashModeEcho, FlashResult, FlashShare, FlashShotId, FlashState};
use noise_model::{CameraNoiseCurve, ChannelNoise, DeviceIdentity, DeviceNoiseTable, IsoPoint, TableProvenance};
use still_contract::denoise::{
    DngOutputMode, DngSampleState, StillDenoiseAlignment, StillDenoiseMode, StillDenoisePlan, StillRunupOutcome,
    StillRunupSkipReason,
};
use still_contract::develop::{DevelopEvent, PrimaryTarget, PrimaryTargetOffer};
use still_contract::frame_choice::NoFrameReason;
use still_contract::plan::{FrameSelection, PrimaryFormat, RawOutput, StillId, StillOutputs, StillPlan};

use super::entry::StillOutcome;
use super::feed::StillFeedRecorder;
use super::gpu::{DenoiseResetPolicy, DenoiseStepKind, FinalRawCaptureMode};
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
                session: "10".to_owned(),
                measured_on: "2026-12-04".to_owned(),
                series: vec!["synthetic".to_owned()],
                gate_tolerance: 0.25,
            },
            vec![curve],
        )
        .expect("таблица шума валидна"),
    )
}

fn rig_with_frames(count: usize, with_noise: bool) -> (EngineRig, Vec<SensorTimestamp>) {
    let mut stream = StreamRig::with_ring(MAIN);
    let frames = stream.offer_many(count);
    let mut rig = engine_rig(StillDevelopConfig::default(), stream);
    if with_noise {
        rig.engine.set_denoise_noise_table(Some(test_noise_table()));
    }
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

fn denoise_plan(id: u64, press_ms: i64, mode: StillDenoiseMode, raw: RawOutput, dng_mode: DngOutputMode) -> StillPlan {
    StillPlan {
        outputs: StillOutputs {
            primary: PrimaryFormat::Jpeg,
            raw,
            dng_mode,
            ..Default::default()
        },
        denoise: StillDenoisePlan {
            mode,
            alignment: StillDenoiseAlignment::GyroAndImage,
            runup_frames: None,
            ..Default::default()
        },
        ..plan(id, press_ms)
    }
}

fn finish_readback(rig: &mut EngineRig, id: StillId, sink: &super::test_support::Sink) -> Vec<DevelopEvent> {
    for _ in 0..24 {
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
        rig.clock.advance(Duration::from_millis(10));
    }
    sink.take()
}

fn secured_facts(events: &[DevelopEvent]) -> &still_contract::shot::StillFrameFacts {
    match events.first() {
        Some(DevelopEvent::Secured { facts, .. }) => facts,
        other => panic!("ожидали Secured первым событием, получили {other:?}"),
    }
}

#[test]
fn full_runup_runs_four_predecessors_in_chronological_order_and_returns_all_leases() {
    let (mut rig, frames) = rig_with_frames(7, true);
    let press_idx = 5;
    let id = StillId(1);
    let sink = rig.begin(denoise_plan(
        id.0,
        press_idx as i64 * 10 + 5,
        StillDenoiseMode::Bilateral5x5,
        RawOutput::Skip,
        DngOutputMode::Untouched,
    ));

    let events = finish_readback(&mut rig, id, &sink);
    assert!(matches!(events.last(), Some(DevelopEvent::PrimaryReadback { .. })));

    let facts = secured_facts(&events);
    assert_eq!(facts.sensor_timestamp, frames[press_idx]);
    assert_eq!(facts.runup, StillRunupOutcome::Full { frames_used: 4 });
    assert_eq!(facts.dng_samples, DngSampleState::Untouched);

    let gpu = rig.gpu.lock().unwrap();
    assert_eq!(gpu.cleaned_develops, 1);
    assert!(
        gpu.captured.is_empty(),
        "сырой захват в Off-режим не должен запускаться"
    );
    let expected_ts = vec![frames[1], frames[2], frames[3], frames[4], frames[5]];
    let actual_ts: Vec<SensorTimestamp> = gpu.denoise_steps.iter().map(|s| s.0).collect();
    assert_eq!(actual_ts, expected_ts, "разбег должен идти от старейшего к выбранному");
    assert_eq!(gpu.denoise_steps[0].4, DenoiseResetPolicy::ResetForNewShot);
    for step in &gpu.denoise_steps[1..4] {
        assert_eq!(step.3, DenoiseStepKind::Runup);
        assert_eq!(step.4, DenoiseResetPolicy::ContinueRun);
    }
    assert_eq!(
        gpu.denoise_steps[4].3,
        DenoiseStepKind::Final {
            raw_capture: FinalRawCaptureMode::NotNeeded,
            cleaned_dng_level_scale: None,
        }
    );
    assert_eq!(gpu.leases_leaked, 0);
    assert_eq!(gpu.denoise_strengths, vec![denoise_model::DenoiseStrength::Standard; 5]);

    let diag = rig.engine.diagnostics();
    assert_eq!(diag.denoise.runup_full, 1);
}

#[test]
fn short_ring_and_empty_ring_shoot_immediately_with_honest_outcomes() {
    // 3 кадра → у выбранного frames[2] ровно 2 предшественника (меньше запрошенных 4).
    let (mut short_rig, short_frames) = rig_with_frames(3, true);
    let sink = short_rig.begin(denoise_plan(
        10,
        25,
        StillDenoiseMode::ChromaOnlyHalfRes,
        RawOutput::Skip,
        DngOutputMode::Untouched,
    ));
    let events = finish_readback(&mut short_rig, StillId(10), &sink);
    let facts = secured_facts(&events);
    assert_eq!(
        facts.runup,
        StillRunupOutcome::Short {
            frames_used: 2,
            requested: 4
        }
    );
    let actual_ts: Vec<SensorTimestamp> = short_rig
        .gpu
        .lock()
        .unwrap()
        .denoise_steps
        .iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(actual_ts, vec![short_frames[0], short_frames[1], short_frames[2]]);
    assert_eq!(short_rig.engine.diagnostics().denoise.runup_short, 1);

    // 1 кадр → 0 предшественников.
    let (mut empty_rig, single_frame) = rig_with_frames(1, true);
    let sink = empty_rig.begin(denoise_plan(
        11,
        5,
        StillDenoiseMode::Bilateral5x5,
        RawOutput::Skip,
        DngOutputMode::Untouched,
    ));
    let events = finish_readback(&mut empty_rig, StillId(11), &sink);
    let facts = secured_facts(&events);
    assert_eq!(
        facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::RingHadNoPredecessors
        }
    );
    let actual_ts: Vec<SensorTimestamp> = empty_rig
        .gpu
        .lock()
        .unwrap()
        .denoise_steps
        .iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(actual_ts, vec![single_frame[0]]);
    assert_eq!(empty_rig.engine.diagnostics().denoise.runup_skipped_empty_ring, 1);
}

#[test]
fn flash_frame_skips_ring_predecessors_even_when_ring_is_full() {
    let (mut rig, ambient_frames) = rig_with_frames(6, true);
    let shot = FlashShotId(42);
    rig.gpu.lock().unwrap().raw_fill = Some(543);
    let mut recorder = StillFeedRecorder::default();
    recorder.note_flash_plan(FlashFramePlan {
        shot,
        ambient_frame: *ambient_frames.last().unwrap(),
        led_white: WhiteBalanceSetting {
            temperature: ColorTemperature::from_kelvin(5_500.0).expect("температура"),
            tint: Tint::from_duv(0.0).expect("оттенок"),
        },
        mid_gray_product: ExposureProduct::from_result(Duration::from_millis(10), 100).unwrap(),
        flash_share: FlashShare::new(0.6),
    });
    rig.engine.ingest_feed(recorder.take());

    let flash_ts = rig.stream.offer_flash_still(
        shot.0,
        FlashResult {
            mode: Some(FlashModeEcho::Single),
            state: Some(FlashState::Fired),
        },
    );
    let plan = StillPlan {
        selection: FrameSelection::FlashFrame { shot },
        ..denoise_plan(
            20,
            65,
            StillDenoiseMode::Bilateral5x5,
            RawOutput::Skip,
            DngOutputMode::Untouched,
        )
    };
    let sink = rig.begin(plan);
    let events = finish_readback(&mut rig, StillId(20), &sink);
    let facts = secured_facts(&events);
    assert_eq!(
        facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::FlashFrame
        }
    );

    let gpu = rig.gpu.lock().unwrap();
    assert_eq!(
        gpu.denoise_steps.len(),
        1,
        "вспышка не смешивается с соседями по кольцу"
    );
    assert_eq!(gpu.denoise_steps[0].0, flash_ts);
    assert_eq!(
        gpu.denoise_steps[0].3,
        DenoiseStepKind::Final {
            raw_capture: FinalRawCaptureMode::CaptureUntouched,
            cleaned_dng_level_scale: None,
        }
    );
    assert_eq!(rig.engine.diagnostics().denoise.runup_skipped_flash, 1);
}

#[test]
fn missing_noise_model_falls_back_to_raw_capture_with_explicit_outcome() {
    let (mut rig, frames) = rig_with_frames(5, false);
    let sink = rig.begin(denoise_plan(
        30,
        35,
        StillDenoiseMode::Bilateral5x5,
        RawOutput::Dng,
        DngOutputMode::Cleaned,
    ));
    let events = finish_readback(&mut rig, StillId(30), &sink);
    let facts = secured_facts(&events);
    assert_eq!(
        facts.runup,
        StillRunupOutcome::Skipped {
            reason: StillRunupSkipReason::NoiseModelUnavailable
        }
    );
    assert_eq!(facts.dng_samples, DngSampleState::Untouched);

    let gpu = rig.gpu.lock().unwrap();
    assert!(gpu.denoise_steps.is_empty());
    assert_eq!(gpu.captured, vec![frames[3]]);
    assert_eq!(gpu.cleaned_develops, 0);
    assert_eq!(rig.engine.diagnostics().denoise.runup_skipped_no_noise_model, 1);
}

#[test]
fn cleaned_and_untouched_dng_modes_set_facts_and_export_samples() {
    let (mut rig, _) = rig_with_frames(6, true);
    let cleaned_sink = rig.begin(denoise_plan(
        40,
        45,
        StillDenoiseMode::Bilateral5x5,
        RawOutput::Dng,
        DngOutputMode::Cleaned,
    ));
    let events = finish_readback(&mut rig, StillId(40), &cleaned_sink);
    let (facts, raw) = match events.first() {
        Some(DevelopEvent::Secured { facts, raw }) => (facts, raw),
        other => panic!("ожидали Secured, получили {other:?}"),
    };
    assert_eq!(facts.dng_samples, DngSampleState::Cleaned { level_scale: 64 });
    assert!(raw.is_some());
    assert_eq!(rig.engine.diagnostics().denoise.cleaned_dng_exported, 1);
    assert_eq!(
        rig.gpu.lock().unwrap().denoise_steps.last().unwrap().3,
        DenoiseStepKind::Final {
            raw_capture: FinalRawCaptureMode::NotNeeded,
            cleaned_dng_level_scale: Some(64),
        }
    );

    let untouched_sink = rig.begin(denoise_plan(
        41,
        45,
        StillDenoiseMode::Bilateral5x5,
        RawOutput::Dng,
        DngOutputMode::Untouched,
    ));
    let events = finish_readback(&mut rig, StillId(41), &untouched_sink);
    let (facts, raw) = match events.first() {
        Some(DevelopEvent::Secured { facts, raw }) => (facts, raw),
        other => panic!("ожидали Secured, получили {other:?}"),
    };
    assert_eq!(facts.dng_samples, DngSampleState::Untouched);
    assert!(raw.is_some());
    assert_eq!(
        rig.gpu.lock().unwrap().denoise_steps.last().unwrap().3,
        DenoiseStepKind::Final {
            raw_capture: FinalRawCaptureMode::CaptureUntouched,
            cleaned_dng_level_scale: None,
        }
    );
}

#[test]
fn failure_timeout_and_detach_mid_runup_never_leak_unsubmitted_leases() {
    // 1) Сбой шага шумодава после старта: все неотправленные предшественники возвращаются без утечки.
    {
        let (mut rig, _) = rig_with_frames(6, true);
        let before = rig.stream.stream.counters();
        rig.gpu.lock().unwrap().denoise_polls_needed = 1;
        rig.gpu.lock().unwrap().fail_denoise_poll = true;
        let sink = rig.begin(denoise_plan(
            50,
            45,
            StillDenoiseMode::Bilateral5x5,
            RawOutput::Skip,
            DngOutputMode::Untouched,
        ));
        for _ in 0..8 {
            rig.engine.advance();
        }
        assert!(matches!(
            sink.take().as_slice(),
            [DevelopEvent::NotSecured {
                reason: NoFrameReason::CaptureFailed,
                ..
            }]
        ));
        let after = rig.stream.stream.counters();
        assert_eq!(after.leaked_leases - before.leaked_leases, 0);
        assert_eq!(after.released_after_fence - before.released_after_fence, 1);
        assert_eq!(after.released_unused - before.released_unused, 4);
    }

    // 2) Зависший шаг (таймаут): утекает ТОЛЬКО активный лизинг на GPU (1 шт.), остальные 4 возвращаются сразу.
    {
        let (mut rig, _) = rig_with_frames(6, true);
        let before = rig.stream.stream.counters();
        rig.gpu.lock().unwrap().denoise_forever = true;
        let sink = rig.begin(denoise_plan(
            51,
            45,
            StillDenoiseMode::Bilateral5x5,
            RawOutput::Skip,
            DngOutputMode::Untouched,
        ));
        rig.engine.advance(); // выбирает кадр и стартует step 0 (frames[0])
        rig.clock.advance(Duration::from_millis(6_000));
        rig.engine.advance();
        assert!(matches!(
            sink.take().as_slice(),
            [DevelopEvent::NotSecured {
                reason: NoFrameReason::CaptureFailed,
                ..
            }]
        ));
        assert_eq!(rig.gpu.lock().unwrap().leases_leaked, 1);
        let after = rig.stream.stream.counters();
        assert_eq!(after.leaked_leases - before.leaked_leases, 1);
        assert_eq!(after.released_unused - before.released_unused, 4);
    }

    // 3) Отсоединение surface во время Denoising: снимок доводится до конца без экрана.
    {
        let (mut rig, _) = rig_with_frames(6, true);
        rig.gpu.lock().unwrap().denoise_polls_needed = 1;
        let sink = rig.begin(denoise_plan(
            52,
            45,
            StillDenoiseMode::Bilateral5x5,
            RawOutput::Skip,
            DngOutputMode::Untouched,
        ));
        rig.engine.advance(); // вошли в Denoising
        rig.engine.on_detach();
        assert_eq!(
            rig.engine.queue_len(),
            1,
            "начатый разбег переживает отсоединение surface"
        );
        let events = finish_readback(&mut rig, StillId(52), &sink);
        assert!(matches!(events.last(), Some(DevelopEvent::PrimaryReadback { .. })));
        let diag = rig.engine.diagnostics();
        assert_eq!(diag.gpu_released_without_surface, 1);
        assert!(!rig.engine.has_gpu());
        assert_eq!(rig.gpu.lock().unwrap().leases_leaked, 0);
        let _ = StillOutcome::Rendered;
    }
}
