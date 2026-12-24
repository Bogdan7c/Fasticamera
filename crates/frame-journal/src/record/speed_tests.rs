//! Схема v1, дополнения сессии 02: точная строка каждого нового вида слоя «Скорость и кодер» и записи основы
//! `power_sample`, каждый вариант новых enum-ов. Без записи поле-`Option` не пишется (не `null`).

use super::tests::assert_line;
use super::*;

#[test]
fn video_step_cpu_has_an_exact_line() {
    assert_line(
        SpeedEncoderRecord::VideoStepCpu(VideoStepCpuRecord {
            seq: 11,
            sensor_ns: 5_000,
            slot: 2,
            collect_ns: 10,
            prepare_ns: 20,
            record_ns: 30,
            encoder_ns: 40,
            submit_ns: 50,
            finish_ns: 60,
            queued_frames: 3,
            encoder_images_in_flight: 4,
            encoder_images_held: 5,
        }),
        r#"{"t":42,"n":7,"k":"video_step_cpu","seq":11,"sensor_ns":5000,"slot":2,"collect_ns":10,"prepare_ns":20,"record_ns":30,"encoder_ns":40,"submit_ns":50,"finish_ns":60,"queued_frames":3,"encoder_images_in_flight":4,"encoder_images_held":5}"#,
    );
}

#[test]
fn encoder_present_minimal_and_full() {
    // Заполнитель без номера кадра и без present_id: ключей `seq` и `present_id` нет.
    assert_line(
        SpeedEncoderRecord::EncoderPresent(EncoderPresentRecord {
            seq: None,
            sensor_ns: 1,
            pts_ns: 2,
            kind: EncoderSubmitKind::HiddenFiller,
            present_id: None,
            outcome: EncoderPresentOutcome::Failed,
            present_call_ns: 7,
            in_flight_after: 0,
        }),
        r#"{"t":42,"n":7,"k":"encoder_present","sensor_ns":1,"pts_ns":2,"kind":"hidden_filler","outcome":"failed","present_call_ns":7,"in_flight_after":0}"#,
    );
    assert_line(
        SpeedEncoderRecord::EncoderPresent(EncoderPresentRecord {
            seq: Some(8),
            sensor_ns: 100,
            pts_ns: 200,
            kind: EncoderSubmitKind::Live,
            present_id: Some(33),
            outcome: EncoderPresentOutcome::Presented,
            present_call_ns: 900,
            in_flight_after: 2,
        }),
        r#"{"t":42,"n":7,"k":"encoder_present","seq":8,"sensor_ns":100,"pts_ns":200,"kind":"live","present_id":33,"outcome":"presented","present_call_ns":900,"in_flight_after":2}"#,
    );
}

#[test]
fn encoder_output_inline_first_packet_and_decoupled_full() {
    // Первый пакет системного MP4: нет ожидания слива, нет полей очереди записи.
    assert_line(
        SpeedEncoderRecord::EncoderOutput(EncoderOutputRecord {
            backend: MuxerBackend::SystemMp4,
            write_mode: EncoderWriteMode::Inline,
            raw_pts_us: 1_000,
            dequeued_ns: 2_000_000,
            dequeue_wait_ns: None,
            drain: Some(EncoderDrainTimings {
                busy_ns: 300,
                release_ns: 40,
            }),
            handoff_wait_ns: None,
            queue_depth: None,
        }),
        r#"{"t":42,"n":7,"k":"encoder_output","backend":"system_mp4","write_mode":"inline","raw_pts_us":1000,"dequeued_ns":2000000,"busy_ns":300,"release_ns":40}"#,
    );
    assert_line(
        SpeedEncoderRecord::EncoderOutput(EncoderOutputRecord {
            backend: MuxerBackend::RustMov,
            write_mode: EncoderWriteMode::Decoupled,
            raw_pts_us: 2_000,
            dequeued_ns: 3_000_000,
            dequeue_wait_ns: Some(55),
            drain: Some(EncoderDrainTimings {
                busy_ns: 600,
                release_ns: 70,
            }),
            handoff_wait_ns: Some(0),
            queue_depth: Some(4),
        }),
        r#"{"t":42,"n":7,"k":"encoder_output","backend":"rust_mov","write_mode":"decoupled","raw_pts_us":2000,"dequeued_ns":3000000,"dequeue_wait_ns":55,"busy_ns":600,"release_ns":70,"handoff_wait_ns":0,"queue_depth":4}"#,
    );
}

#[test]
fn muxer_write_system_mp4_with_lock_and_rust_audio_without() {
    assert_line(
        SpeedEncoderRecord::MuxerWrite(MuxerWriteRecord {
            backend: MuxerBackend::SystemMp4,
            track: MuxerTrack::Video,
            raw_pts_us: 500,
            lock_wait_ns: Some(12),
            write_start_ns: 9_000,
            write_ns: 800,
            buffered_before_start: true,
        }),
        r#"{"t":42,"n":7,"k":"muxer_write","backend":"system_mp4","track":"video","raw_pts_us":500,"lock_wait_ns":12,"write_start_ns":9000,"write_ns":800,"buffered_before_start":true}"#,
    );
    assert_line(
        SpeedEncoderRecord::MuxerWrite(MuxerWriteRecord {
            backend: MuxerBackend::RustMp4,
            track: MuxerTrack::Audio,
            raw_pts_us: 600,
            lock_wait_ns: None,
            write_start_ns: 9_500,
            write_ns: 20,
            buffered_before_start: false,
        }),
        r#"{"t":42,"n":7,"k":"muxer_write","backend":"rust_mp4","track":"audio","raw_pts_us":600,"write_start_ns":9500,"write_ns":20,"buffered_before_start":false}"#,
    );
}

#[test]
fn performance_hint_has_an_exact_line_for_every_report_and_target_variant() {
    let cases = [
        (
            HintReportOutcome::Sent,
            HintTargetUpdate::Unchanged,
            "sent",
            "unchanged",
        ),
        (HintReportOutcome::Failed, HintTargetUpdate::Sent, "failed", "sent"),
        (HintReportOutcome::Sent, HintTargetUpdate::Failed, "sent", "failed"),
    ];
    for (report, target_update, report_name, update_name) in cases {
        assert_line(
            SpeedEncoderRecord::PerformanceHint(PerformanceHintRecord {
                seq: 1,
                sensor_ns: 2,
                target_ns: 16_000_000,
                actual_ns: 9_000_000,
                cpu_ns: 4_000_000,
                gpu_ns: 5_000_000,
                report,
                target_update,
            }),
            &format!(
                r#"{{"t":42,"n":7,"k":"performance_hint","seq":1,"sensor_ns":2,"target_ns":16000000,"actual_ns":9000000,"cpu_ns":4000000,"gpu_ns":5000000,"report":"{report_name}","target_update":"{update_name}"}}"#
            ),
        );
    }
}

#[test]
fn power_sample_minimal_and_full() {
    // Платформа не дала ничего, кроме уровня нагрева: необязательных ключей нет.
    assert_line(
        BaseRecord::PowerSample(PowerSampleRecord {
            thermal_status: ThermalLevel::None,
            headroom: None,
            battery_temp_dc: None,
            charging: ChargingState::Unknown,
            power_source: PowerSource::Unknown,
            battery_level_pct: None,
        }),
        r#"{"t":42,"n":7,"k":"power_sample","thermal_status":"none","charging":"unknown","power_source":"unknown"}"#,
    );
    assert_line(
        BaseRecord::PowerSample(PowerSampleRecord {
            thermal_status: ThermalLevel::Severe,
            headroom: Some(0.75),
            battery_temp_dc: Some(-15),
            charging: ChargingState::Charging,
            power_source: PowerSource::Wireless,
            battery_level_pct: Some(64),
        }),
        r#"{"t":42,"n":7,"k":"power_sample","thermal_status":"severe","headroom":0.75,"battery_temp_dc":-15,"charging":"charging","power_source":"wireless","battery_level_pct":64}"#,
    );
}

#[test]
fn charging_and_power_source_use_frozen_names() {
    for (state, name) in [
        (ChargingState::Charging, "charging"),
        (ChargingState::Discharging, "discharging"),
        (ChargingState::Full, "full"),
        (ChargingState::NotCharging, "not_charging"),
        (ChargingState::Unknown, "unknown"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), name);
    }
    for (source, name) in [
        (PowerSource::Unplugged, "unplugged"),
        (PowerSource::Ac, "ac"),
        (PowerSource::Usb, "usb"),
        (PowerSource::Wireless, "wireless"),
        (PowerSource::Dock, "dock"),
        (PowerSource::Unknown, "unknown"),
    ] {
        assert_eq!(serde_json::to_value(source).unwrap(), name);
    }
    for (mode, name) in [
        (EncoderWriteMode::Inline, "inline"),
        (EncoderWriteMode::Decoupled, "decoupled"),
    ] {
        assert_eq!(serde_json::to_value(mode).unwrap(), name);
    }
}
