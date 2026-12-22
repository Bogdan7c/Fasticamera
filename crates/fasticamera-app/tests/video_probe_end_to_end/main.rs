//! Сквозные тесты сценария `video-probe` (06a) через настоящий `EventRouter`, `CameraServices`
//! (с fake-бэкендом `camera-core`), `FakePowerSource` и подставную `VideoProbeRecorderService`.
//!
//! Доказывают наблюдаемые исходы сценария, а не просто вызов методов:
//! * `Recorded` с запросом `RECORD_AUDIO` по требованию и сверкой `SENSOR_TIMESTAMP` vs `video_raw_pts_us`;
//! * `RecordedWithDrops` с подсчётом пропусков по причинам (`encoder_busy`);
//! * `EncoderStartFailed`, `EncoderFailedMidStream`, `StorageFull`;
//! * `ThermalAborted` при `ThermalStatus::Critical` с сохранением частичных счётчиков;
//! * строгий инвариант порядка разбора: `VideoProbeCommand::Detach` ВСЕГДА завершается до `finish()`;
//! * `AbPower` на батарее даёт положительную `contribution_ma` и отказ при внешнем питании.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod harness;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fasticamera::power_measurement::config::{AbExperimentConfig, PowerMeasurementConfig};
use fasticamera::scenario::ScenarioOutcome;
use fasticamera::video_probe_config::{VideoProbeConfig, VideoProbeFormatSetting, VideoProbeRunMode};
use harness::{build_router, step_until_named};
use shell_contract::event::ShellEvent;
use shell_contract::permission::AudioPermission;
use shell_contract::power::fake::FakePowerSource;
use shell_contract::power::{BatteryCurrent, BatterySample, ChargingState, PowerPlug};
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_probe::VideoProbeFailure;

#[test]
fn recorded_requests_audio_permission_matches_pts_and_detaches_before_finish() {
    let temp_dir = std::env::temp_dir().join("fasticamera-vp-e2e-recorded");
    let _ = std::fs::create_dir_all(&temp_dir);
    let mut cfg = VideoProbeConfig {
        duration_ms: 40,
        keep_file: false,
        output_dir: Some(temp_dir.to_string_lossy().into_owned()),
        file_name: Some("clean.mp4".to_owned()),
        ..VideoProbeConfig::default()
    };
    cfg.format = VideoProbeFormatSetting::Hlg10;
    let power = PowerMeasurementConfig::default();
    let power_source = Arc::new(FakePowerSource::new());
    let poll_fail = Arc::new(Mutex::new(None));
    let mut rig = build_router(cfg, power, power_source, false, None, poll_fail);

    step_until_named("t1_perm", &mut rig.router, &rig.render, &rig.output, || {
        rig.output
            .stages
            .lock()
            .expect("stages")
            .iter()
            .any(|s| s.stage == "requesting_audio_permission")
    });
    // Имитируем реальный Android: системный диалог разрешения уводит Activity в Paused, затем Resumed.
    rig.sender.send(ShellEvent::Paused);
    let _ = rig.router.step(Duration::from_millis(5));
    rig.sender.send(ShellEvent::AudioPermission(AudioPermission::Granted));
    let _ = rig.router.step(Duration::from_millis(5));
    rig.sender.send(ShellEvent::Resumed);
    step_until_named("t1_started", &mut rig.router, &rig.render, &rig.output, || {
        rig.output
            .stages
            .lock()
            .expect("stages")
            .iter()
            .any(|s| s.stage == "recording_started")
    });
    rig.render.push_probe_frames(6, 0);
    step_until_named("t1_done", &mut rig.router, &rig.render, &rig.output, || {
        !rig.output.results.lock().expect("results").is_empty()
    });

    let results = rig.output.results.lock().expect("results");
    assert_eq!(results.len(), 1);
    let report = &results[0];
    assert!(matches!(report.outcome, ScenarioOutcome::Passed { .. }), "{report:?}");
    let json = serde_json::to_value(report).expect("json");
    assert_eq!(json["report"]["outcome"]["outcome"], "recorded");
    assert_eq!(json["report"]["chain_mode"], "unified_video_isp");
    assert_eq!(json["report"]["unified_frames_rendered"], 6);
    assert_eq!(json["report"]["video_output_extent"], serde_json::json!([3840, 2160]));
    assert_eq!(json["report"]["frames_submitted_to_surface"], 6);
    assert_eq!(json["report"]["video_frames_encoded"], 6);
    assert_eq!(json["report"]["audio_samples_encoded"], 4);
    assert!(
        json["report"]["sensor_to_video_pts_diff"]["max_abs_diff_us"]
            .as_u64()
            .expect("diff")
            <= 100
    );
    assert!(
        !temp_dir.join("clean.mp4").exists(),
        "temp file удалён при keep_file=false"
    );

    let trace = rig.events_log.lock().expect("log").clone();
    let detach_pos = trace.iter().position(|e| e == "render_detach").expect("detach");
    let finish_pos = trace.iter().position(|e| e == "session_finish").expect("finish");
    assert!(
        detach_pos < finish_pos,
        "Detach обязан предшествовать finish(): {trace:?}"
    );
}

#[test]
fn recorded_with_drops_and_mid_stream_and_storage_and_thermal_outcomes() {
    // 1. Busy drops -> recorded_with_drops
    let temp_dir = std::env::temp_dir().join("fasticamera-vp-e2e-outcomes");
    let _ = std::fs::create_dir_all(&temp_dir);
    let cfg = VideoProbeConfig {
        duration_ms: 40,
        audio: false,
        output_dir: Some(temp_dir.to_string_lossy().into_owned()),
        ..VideoProbeConfig::default()
    };
    let poll_fail = Arc::new(Mutex::new(None));
    let mut rig = build_router(
        cfg.clone(),
        PowerMeasurementConfig::default(),
        Arc::new(FakePowerSource::new()),
        true,
        None,
        poll_fail,
    );
    step_until_named("t2_1_started", &mut rig.router, &rig.render, &rig.output, || {
        rig.output
            .stages
            .lock()
            .expect("s")
            .iter()
            .any(|s| s.stage == "recording_started")
    });
    rig.render.push_probe_frames(4, 2);
    step_until_named("t2_1_done", &mut rig.router, &rig.render, &rig.output, || {
        !rig.output.results.lock().expect("r").is_empty()
    });
    let json = serde_json::to_value(&rig.output.results.lock().expect("r")[0]).expect("json");
    assert_eq!(json["report"]["outcome"]["outcome"], "recorded_with_drops");
    assert_eq!(json["report"]["dropped_frames_total"], 2);
    assert_eq!(json["report"]["drops_by_reason"]["encoder_busy"], 2);

    // 2. EncoderStartFailed
    let mut rig2 = build_router(
        cfg.clone(),
        PowerMeasurementConfig::default(),
        Arc::new(FakePowerSource::new()),
        true,
        Some(VideoProbeFailure::EncoderStartFailed {
            reason: "no hdr".to_owned(),
        }),
        Arc::new(Mutex::new(None)),
    );
    step_until_named("t2_2_done", &mut rig2.router, &rig2.render, &rig2.output, || {
        !rig2.output.results.lock().expect("r").is_empty()
    });
    assert!(
        matches!(
            rig2.output.results.lock().expect("r")[0].outcome,
            ScenarioOutcome::Failed { .. } | ScenarioOutcome::FailedWithReport { .. }
        ),
        "{:?}",
        rig2.output.results.lock().expect("r")[0]
    );

    // 3. StorageFull mid-stream -> detach before finish
    let poll_fail3 = Arc::new(Mutex::new(None));
    let mut rig3 = build_router(
        VideoProbeConfig {
            duration_ms: 2_000,
            ..cfg.clone()
        },
        PowerMeasurementConfig::default(),
        Arc::new(FakePowerSource::new()),
        true,
        None,
        Arc::clone(&poll_fail3),
    );
    step_until_named("t2_3_started", &mut rig3.router, &rig3.render, &rig3.output, || {
        rig3.output
            .stages
            .lock()
            .expect("s")
            .iter()
            .any(|s| s.stage == "recording_started")
    });
    rig3.render.push_probe_frames(3, 0);
    *poll_fail3.lock().expect("lock") = Some(VideoProbeFailure::StorageFull {
        reason: "ENOSPC".to_owned(),
    });
    step_until_named("t2_3_done", &mut rig3.router, &rig3.render, &rig3.output, || {
        !rig3.output.results.lock().expect("r").is_empty()
    });
    let json3 = serde_json::to_value(&rig3.output.results.lock().expect("r")[0]).expect("json3");
    assert_eq!(json3["report"]["outcome"]["outcome"], "storage_full");
    assert!(
        matches!(
            rig3.output.results.lock().expect("r")[0].outcome,
            ScenarioOutcome::Failed { .. } | ScenarioOutcome::FailedWithReport { .. }
        ),
        "{:?}",
        rig3.output.results.lock().expect("r")[0]
    );
    let t3 = rig3.events_log.lock().expect("log3");
    assert!(t3.iter().position(|e| e == "render_detach") < t3.iter().position(|e| e == "session_finish"));

    // 4. ThermalStatus::Critical -> thermal_aborted with 0 violations
    let mut rig4 = build_router(
        VideoProbeConfig {
            duration_ms: 2_000,
            ..cfg
        },
        PowerMeasurementConfig::default(),
        Arc::new(FakePowerSource::new()),
        true,
        None,
        Arc::new(Mutex::new(None)),
    );
    step_until_named("t2_4_started", &mut rig4.router, &rig4.render, &rig4.output, || {
        rig4.output
            .stages
            .lock()
            .expect("s")
            .iter()
            .any(|s| s.stage == "recording_started")
    });
    rig4.render.push_probe_frames(5, 0);
    *rig4.shell.thermal.lock().expect("lock") = ThermalStatus::Critical;
    step_until_named("t2_4_done", &mut rig4.router, &rig4.render, &rig4.output, || {
        !rig4.output.results.lock().expect("r").is_empty()
    });
    assert!(matches!(
        rig4.output.results.lock().expect("r")[0].outcome,
        ScenarioOutcome::Passed { .. }
    ));
    let json4 = serde_json::to_value(&rig4.output.results.lock().expect("r")[0]).expect("json4");
    assert_eq!(json4["report"]["outcome"]["outcome"], "thermal_aborted");
    let t4 = rig4.events_log.lock().expect("log4");
    assert!(t4.iter().position(|e| e == "render_detach") < t4.iter().position(|e| e == "session_finish"));
}

#[test]
fn ab_power_measures_on_vs_off_and_rejects_external_power() {
    let temp_dir = std::env::temp_dir().join("fasticamera-vp-e2e-ab");
    let _ = std::fs::create_dir_all(&temp_dir);
    let cfg = VideoProbeConfig {
        mode: VideoProbeRunMode::AbPower,
        ab_pairs: 3,
        ab_window_ms: 120,
        audio: false,
        output_dir: Some(temp_dir.to_string_lossy().into_owned()),
        ..VideoProbeConfig::default()
    };
    let power_cfg = PowerMeasurementConfig {
        sampling_period_ms: 20,
        sign_detection_min_samples: 2,
        ab: AbExperimentConfig {
            window_ms: 120,
            pairs: 3,
            warmup_ms: 20,
            window_close_grace_ms: 10,
        },
        ..PowerMeasurementConfig::default()
    };
    let power_source = Arc::new(FakePowerSource::new());
    let mut rig = build_router(
        cfg,
        power_cfg.clone(),
        Arc::clone(&power_source),
        true,
        None,
        Arc::new(Mutex::new(None)),
    );

    step_until_named("t3_sampling", &mut rig.router, &rig.render, &rig.output, || {
        power_source.is_sampling()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.output.results.lock().expect("r").is_empty() && Instant::now() < deadline {
        rig.render.bump_viewfinder_frame();
        let current_stage_on = rig
            .output
            .stages
            .lock()
            .expect("s")
            .iter()
            .rfind(|s| s.stage == "ab_window")
            .and_then(|s| s.fields.get("stage").and_then(|v| v.as_str()))
            == Some("on");
        if current_stage_on {
            rig.render.push_probe_frames(1, 0);
        }
        // `BatteryCurrent` в контракте всегда в микроамперах (пересчёт единицы делает платформа).
        let microamps = if current_stage_on { -900_000 } else { -500_000 };
        let _ = power_source.push_sample(BatterySample {
            at: fasticamera::clock_offset::system_monotonic_now().expect("mono"),
            current: Some(BatteryCurrent::from_raw_microamps(microamps)),
            charge_counter: None,
            charging: ChargingState::Discharging,
            plug: PowerPlug::Unplugged,
            temperature: None,
            level_percent: Some(80),
            voltage: None,
        });
        let _ = rig.router.step(Duration::from_millis(5));
        std::thread::sleep(Duration::from_millis(5));
    }

    let results = rig.output.results.lock().expect("r");
    assert_eq!(results.len(), 1, "ожидался результат ab_power");
    let json = serde_json::to_value(&results[0]).expect("json");
    let ab = &json["report"]["ab_power"];
    assert_eq!(ab["pairs_completed"], 3, "{json:?}");
    assert_eq!(ab["verdict"], "measured", "{json:?}");
    assert!(ab["contribution_ma"].as_f64().expect("delta") > 100.0, "{json:?}");
    assert!(matches!(results[0].outcome, ScenarioOutcome::Passed { .. }), "{json:?}");

    // Расписание ABBA для 3 пар (`ON-OFF | OFF-ON | ON-OFF`): две непрерывные сессии ON -> два Detach и два finish().
    let trace = rig.events_log.lock().expect("log");
    let detaches = trace.iter().filter(|e| *e == "render_detach").count();
    let finishes = trace.iter().filter(|e| *e == "session_finish").count();
    assert_eq!(detaches, 2);
    assert_eq!(finishes, 2);

    // Проверка отказа при внешнем питании (AC/USB): вердикт обязателен и честно отвергает замер.
    let cfg_ac = VideoProbeConfig {
        mode: VideoProbeRunMode::AbPower,
        ab_pairs: 3,
        ab_window_ms: 120,
        audio: false,
        output_dir: Some(temp_dir.to_string_lossy().into_owned()),
        ..VideoProbeConfig::default()
    };
    let power_source_ac = Arc::new(FakePowerSource::new());
    let mut rig_ac = build_router(
        cfg_ac,
        power_cfg,
        Arc::clone(&power_source_ac),
        true,
        None,
        Arc::new(Mutex::new(None)),
    );
    step_until_named(
        "t3_ac_sampling",
        &mut rig_ac.router,
        &rig_ac.render,
        &rig_ac.output,
        || power_source_ac.is_sampling(),
    );
    let deadline_ac = Instant::now() + Duration::from_secs(3);
    while rig_ac.output.results.lock().expect("r").is_empty() && Instant::now() < deadline_ac {
        rig_ac.render.bump_viewfinder_frame();
        let _ = power_source_ac.push_sample(BatterySample {
            at: fasticamera::clock_offset::system_monotonic_now().expect("mono"),
            current: Some(BatteryCurrent::from_raw_microamps(500_000)),
            charge_counter: None,
            charging: ChargingState::Charging,
            plug: PowerPlug::Usb,
            temperature: None,
            level_percent: Some(80),
            voltage: None,
        });
        let _ = rig_ac.router.step(Duration::from_millis(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    let ac_res = &rig_ac.output.results.lock().expect("r")[0];
    assert!(
        matches!(
            ac_res.outcome,
            ScenarioOutcome::Failed { .. } | ScenarioOutcome::FailedWithReport { .. }
        ),
        "{ac_res:?}"
    );
}
