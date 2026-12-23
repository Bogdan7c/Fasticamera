//! Схема v1 заморожена: по одному тесту точной строки на каждый вид, событие и действие.
//! Тест сверяет и сам текст строки, и согласованность `kind_name`/`event_name` с тем, что реально записано.

use super::*;

fn line_of(record: impl Into<QueuedRecord>) -> String {
    let mut buffer = Vec::new();
    append_json_line(
        &StampedRecord {
            timestamp_ns: 42,
            ordinal: JournalOrdinal::from_raw(7),
            record: record.into(),
        },
        &mut buffer,
    )
    .unwrap();
    String::from_utf8(buffer).unwrap()
}

/// Проверяет точную строку и что имя вида/события из `QueuedRecord` совпадает с записанным в JSON.
pub(super) fn assert_line(record: impl Into<QueuedRecord>, expected: &str) {
    let record: QueuedRecord = record.into();
    let text = line_of(record.clone());
    assert_eq!(text, format!("{expected}\n"));
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["k"], record.kind_name());
    match record.event_name() {
        Some(name) => {
            let written = parsed.get("event").or_else(|| parsed.get("action")).unwrap();
            assert_eq!(written, name);
        }
        None => {
            // Действия называются полем `action`, но в карту событий не входят.
            if let Some(action) = parsed.get("action") {
                assert_eq!(parsed["k"], "action");
                assert!(action.is_string());
            }
        }
    }
    assert!(!text.contains("null"), "отсутствующие поля не пишутся: {text}");
}

fn base(record: BaseRecord) -> BaseRecord {
    record
}

#[test]
fn camera_frame_minimal_and_full() {
    assert_line(
        BaseRecord::CameraFrame(CameraFrameRecord {
            seq: 7,
            sensor_ns: 1000,
            frame_number: None,
            exposure_ns: None,
            iso: None,
            frame_duration_ns: None,
            meta: MetaState::Missing,
            missing_reason: Some(StaticLabel::new("no_result")),
        }),
        r#"{"t":42,"n":7,"k":"camera_frame","seq":7,"sensor_ns":1000,"meta":"missing","missing_reason":"no_result"}"#,
    );
    assert_line(
        BaseRecord::CameraFrame(CameraFrameRecord {
            seq: 8,
            sensor_ns: 2000,
            frame_number: Some(5),
            exposure_ns: Some(8_000_000),
            iso: Some(400),
            frame_duration_ns: Some(16_666_666),
            meta: MetaState::Paired,
            missing_reason: None,
        }),
        r#"{"t":42,"n":7,"k":"camera_frame","seq":8,"sensor_ns":2000,"frame_number":5,"exposure_ns":8000000,"iso":400,"frame_duration_ns":16666666,"meta":"paired"}"#,
    );
}

#[test]
fn video_step_and_gpu() {
    assert_line(
        BaseRecord::VideoStep(VideoStepRecord {
            seq: 1,
            sensor_ns: 10,
            slot: 2,
            route: StaticLabel::new("direct"),
            wait_ns: 5,
            cpu_ns: 6,
            outcome: VideoStepOutcome::IspRecordFailed,
        }),
        r#"{"t":42,"n":7,"k":"video_step","seq":1,"sensor_ns":10,"slot":2,"route":"direct","wait_ns":5,"cpu_ns":6,"outcome":"isp_record_failed"}"#,
    );
    assert_line(
        BaseRecord::VideoStepGpu(VideoStepGpuRecord {
            seq: 1,
            sensor_ns: 10,
            slot: 2,
            gpu_total_ns: 900,
            denoise_align_ns: None,
            isp_warp_ns: Some(30),
            encoder_compose_ns: None,
        }),
        r#"{"t":42,"n":7,"k":"video_step_gpu","seq":1,"sensor_ns":10,"slot":2,"gpu_total_ns":900,"isp_warp_ns":30}"#,
    );
}

#[test]
fn encoder_submit_all_kinds_and_outcomes() {
    assert_line(
        BaseRecord::EncoderSubmit(EncoderSubmitRecord {
            seq: None,
            sensor_ns: 1,
            pts_ns: 2,
            kind: EncoderSubmitKind::HiddenFiller,
            outcome: EncoderSubmitOutcome::Dropped,
            drop_reason: Some(StaticLabel::new("encoder_busy")),
            encoder_present_id: Some(9),
        }),
        r#"{"t":42,"n":7,"k":"encoder_submit","sensor_ns":1,"pts_ns":2,"kind":"hidden_filler","outcome":"dropped","drop_reason":"encoder_busy","encoder_present_id":9}"#,
    );
    for (kind, name) in [
        (EncoderSubmitKind::Live, "live"),
        (EncoderSubmitKind::FrontDuplicate, "front_duplicate"),
        (EncoderSubmitKind::HeldTransition, "held_transition"),
    ] {
        let text = line_of(BaseRecord::EncoderSubmit(EncoderSubmitRecord {
            seq: Some(3),
            sensor_ns: 1,
            pts_ns: 2,
            kind,
            outcome: EncoderSubmitOutcome::Queued,
            drop_reason: None,
            encoder_present_id: None,
        }));
        assert_eq!(
            text,
            format!(
                r#"{{"t":42,"n":7,"k":"encoder_submit","seq":3,"sensor_ns":1,"pts_ns":2,"kind":"{name}","outcome":"queued"}}"#
            ) + "\n"
        );
    }
}

#[test]
fn muxer_packet_written_and_dropped() {
    assert_line(
        BaseRecord::MuxerPacket(MuxerPacketRecord {
            backend: MuxerBackend::RustMov,
            track: MuxerTrack::Video,
            raw_pts_us: 1000,
            file_pts_us: Some(1001),
            size_bytes: 4096,
            key_frame: true,
            outcome: MuxerPacketOutcome::Written,
            forced_step_us: Some(1),
        }),
        r#"{"t":42,"n":7,"k":"muxer_packet","backend":"rust_mov","track":"video","raw_pts_us":1000,"file_pts_us":1001,"size_bytes":4096,"key_frame":true,"outcome":"written","forced_step_us":1}"#,
    );
    assert_line(
        BaseRecord::MuxerPacket(MuxerPacketRecord {
            backend: MuxerBackend::SystemMp4,
            track: MuxerTrack::Audio,
            raw_pts_us: -5,
            file_pts_us: None,
            size_bytes: 10,
            key_frame: false,
            outcome: MuxerPacketOutcome::DroppedNegativePts,
            forced_step_us: None,
        }),
        r#"{"t":42,"n":7,"k":"muxer_packet","backend":"system_mp4","track":"audio","raw_pts_us":-5,"size_bytes":10,"key_frame":false,"outcome":"dropped_negative_pts"}"#,
    );
    let rust_mp4 = line_of(BaseRecord::MuxerPacket(MuxerPacketRecord {
        backend: MuxerBackend::RustMp4,
        track: MuxerTrack::Video,
        raw_pts_us: 0,
        file_pts_us: Some(0),
        size_bytes: 1,
        key_frame: false,
        outcome: MuxerPacketOutcome::Written,
        forced_step_us: None,
    }));
    assert!(rust_mp4.contains(r#""backend":"rust_mp4""#), "{rust_mp4}");
}

#[test]
fn screen_records() {
    assert_line(
        BaseRecord::ScreenTick(ScreenTickRecord {
            tick: 3,
            outcome: ScreenTickOutcome::SkippedPreviousPresentPending,
            swapchain_gen: 1,
            present_id: Some(8),
            shown_seq: Some(4),
            shown_sensor_ns: Some(99),
        }),
        r#"{"t":42,"n":7,"k":"screen_tick","tick":3,"outcome":"skipped_previous_present_pending","swapchain_gen":1,"present_id":8,"shown_seq":4,"shown_sensor_ns":99}"#,
    );
    assert_line(
        BaseRecord::ScreenTick(ScreenTickRecord {
            tick: 4,
            outcome: ScreenTickOutcome::SurfaceLost,
            swapchain_gen: 1,
            present_id: None,
            shown_seq: None,
            shown_sensor_ns: None,
        }),
        r#"{"t":42,"n":7,"k":"screen_tick","tick":4,"outcome":"surface_lost","swapchain_gen":1}"#,
    );
    assert_line(
        BaseRecord::ScreenPresented(ScreenPresentedRecord {
            swapchain_gen: 1,
            present_id: 8,
            actual_ns: 500,
            desired_ns: None,
        }),
        r#"{"t":42,"n":7,"k":"screen_presented","swapchain_gen":1,"present_id":8,"actual_ns":500}"#,
    );
}

#[test]
fn tick_outcomes_use_frozen_names() {
    let names = [
        (ScreenTickOutcome::Presented, "presented"),
        (ScreenTickOutcome::Deferred, "deferred"),
        (ScreenTickOutcome::SkippedUnchanged, "skipped_unchanged"),
        (ScreenTickOutcome::SkippedScreenBusy, "skipped_screen_busy"),
        (ScreenTickOutcome::Suppressed, "suppressed"),
        (ScreenTickOutcome::NeedsRecreate, "needs_recreate"),
        (ScreenTickOutcome::Failed, "failed"),
    ];
    for (outcome, name) in names {
        let value = serde_json::to_value(outcome).unwrap();
        assert_eq!(value, name);
    }
}

fn event_line(event: EventRecord) -> String {
    let text = line_of(base(BaseRecord::Event(event)));
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["k"], "event");
    assert_eq!(parsed["event"], event.name(), "{text}");
    text
}

#[test]
fn every_event_has_exact_line() {
    let cases: Vec<(EventRecord, &str)> = vec![
        (
            EventRecord::FrameLost {
                reason: FrameLostReason::QueueOverflow,
                seq: Some(3),
                sensor_ns: None,
                pts_ns: Some(7),
                lost_frames: None,
                frame_number: None,
                place: None,
            },
            r#"{"t":42,"n":7,"k":"event","event":"frame_lost","reason":"queue_overflow","seq":3,"pts_ns":7}"#,
        ),
        (
            EventRecord::FrameLost {
                reason: FrameLostReason::CameraLost,
                seq: None,
                sensor_ns: None,
                pts_ns: None,
                lost_frames: Some(3),
                frame_number: Some(118),
                place: None,
            },
            r#"{"t":42,"n":7,"k":"event","event":"frame_lost","reason":"camera_lost","lost_frames":3,"frame_number":118}"#,
        ),
        (
            EventRecord::StopTailTimeout {
                boundary_ns: None,
                last_written_sensor_ns: None,
            },
            r#"{"t":42,"n":7,"k":"event","event":"stop_tail_timeout"}"#,
        ),
        (
            EventRecord::StopTailTimeout {
                boundary_ns: Some(900),
                last_written_sensor_ns: Some(850),
            },
            r#"{"t":42,"n":7,"k":"event","event":"stop_tail_timeout","boundary_ns":900,"last_written_sensor_ns":850}"#,
        ),
        (
            EventRecord::frame_discarded(
                17,
                850,
                FrameDiscardPlace::StabilizerLookAhead,
                FrameDiscardCause::StreamEnded,
            ),
            r#"{"t":42,"n":7,"k":"event","event":"frame_discarded","seq":17,"sensor_ns":850,"place":"stabilizer_look_ahead","cause":"stream_ended"}"#,
        ),
        (
            EventRecord::lan_share(LanSharePhase::Off, 0, 0),
            r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"off","connections":0,"bytes_sent":0}"#,
        ),
        (
            EventRecord::lan_share(LanSharePhase::Serving, 2, 1_048_576),
            r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"serving","connections":2,"bytes_sent":1048576}"#,
        ),
        (
            EventRecord::lan_share(LanSharePhase::WaitingForRecording, 1, 18_446_744_073_709_551_615),
            r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"waiting_for_recording","connections":1,"bytes_sent":18446744073709551615}"#,
        ),
        (
            EventRecord::VideoChainLeaked,
            r#"{"t":42,"n":7,"k":"event","event":"video_chain_leaked"}"#,
        ),
        (
            EventRecord::StepRingLeaked,
            r#"{"t":42,"n":7,"k":"event","event":"step_ring_leaked"}"#,
        ),
        (
            EventRecord::TeardownBlockingFallback,
            r#"{"t":42,"n":7,"k":"event","event":"teardown_blocking_fallback"}"#,
        ),
        (
            EventRecord::EncoderLost,
            r#"{"t":42,"n":7,"k":"event","event":"encoder_lost"}"#,
        ),
        (
            EventRecord::StepSubmitFailed,
            r#"{"t":42,"n":7,"k":"event","event":"step_submit_failed"}"#,
        ),
        (
            EventRecord::VideoClockFailed,
            r#"{"t":42,"n":7,"k":"event","event":"video_clock_failed"}"#,
        ),
        (
            EventRecord::IspRecordFailed,
            r#"{"t":42,"n":7,"k":"event","event":"isp_record_failed"}"#,
        ),
        (
            EventRecord::ImportCacheReimport,
            r#"{"t":42,"n":7,"k":"event","event":"import_cache_reimport"}"#,
        ),
        (
            EventRecord::StabilizationDegradedAt {
                seq: None,
                sensor_ns: None,
                cause: StabilizationCause::GyroNoSamples,
            },
            r#"{"t":42,"n":7,"k":"event","event":"stabilization_degraded","cause":"gyro_no_samples"}"#,
        ),
        (
            EventRecord::StreamDegraded { reason: None },
            r#"{"t":42,"n":7,"k":"event","event":"stream_degraded"}"#,
        ),
        (
            EventRecord::StreamDegraded {
                reason: Some(StaticLabel::new("slow")),
            },
            r#"{"t":42,"n":7,"k":"event","event":"stream_degraded","reason":"slow"}"#,
        ),
        (
            EventRecord::ArmFailed {
                reason: StaticLabel::new("no_audio"),
            },
            r#"{"t":42,"n":7,"k":"event","event":"arm_failed","reason":"no_audio"}"#,
        ),
        (
            EventRecord::AttachTimeout,
            r#"{"t":42,"n":7,"k":"event","event":"attach_timeout"}"#,
        ),
        (
            EventRecord::StartFailed {
                reason: StaticLabel::new("media_store"),
            },
            r#"{"t":42,"n":7,"k":"event","event":"start_failed","reason":"media_store"}"#,
        ),
        (
            EventRecord::ThermalChanged {
                from: ThermalLevel::None,
                to: ThermalLevel::Severe,
            },
            r#"{"t":42,"n":7,"k":"event","event":"thermal_changed","from":"none","to":"severe"}"#,
        ),
        (
            EventRecord::AutoStop {
                reason: StaticLabel::new("storage_full"),
            },
            r#"{"t":42,"n":7,"k":"event","event":"auto_stop","reason":"storage_full"}"#,
        ),
        (
            EventRecord::MuxerFailure { reason: None },
            r#"{"t":42,"n":7,"k":"event","event":"muxer_failure"}"#,
        ),
        (
            EventRecord::ShaderSummaryUnavailable {
                stage: StaticLabel::new("video_tail"),
                reason: StaticLabel::new("build_failed"),
            },
            r#"{"t":42,"n":7,"k":"event","event":"shader_summary_unavailable","stage":"video_tail","reason":"build_failed"}"#,
        ),
    ];
    for (event, expected) in cases {
        assert_eq!(event_line(event), format!("{expected}\n"));
    }
}

#[test]
fn frame_lost_reasons_and_thermal_levels_use_frozen_names() {
    for (reason, name) in [
        (FrameLostReason::CameraLost, "camera_lost"),
        (FrameLostReason::QueueOverflow, "queue_overflow"),
        (FrameLostReason::EncoderBusy, "encoder_busy"),
        (FrameLostReason::EncoderError, "encoder_error"),
        (FrameLostReason::RenderNotLive, "render_not_live"),
        (FrameLostReason::NonMonotonic, "non_monotonic"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), name);
    }
    for (level, name) in [
        (ThermalLevel::Light, "light"),
        (ThermalLevel::Moderate, "moderate"),
        (ThermalLevel::Critical, "critical"),
        (ThermalLevel::Emergency, "emergency"),
        (ThermalLevel::Shutdown, "shutdown"),
    ] {
        assert_eq!(serde_json::to_value(level).unwrap(), name);
    }
}

#[test]
fn frame_discard_words_are_frozen() {
    for (place, name) in [
        (FrameDiscardPlace::StabilizerLookAhead, "stabilizer_look_ahead"),
        (FrameDiscardPlace::ViewfinderQueue, "viewfinder_queue"),
        (FrameDiscardPlace::VideoIntake, "video_intake"),
    ] {
        assert_eq!(serde_json::to_value(place).unwrap(), name);
    }
    for (cause, name) in [
        (FrameDiscardCause::StreamEnded, "stream_ended"),
        (FrameDiscardCause::StreamExchanged, "stream_exchanged"),
        (FrameDiscardCause::FacingChanged, "facing_changed"),
        (FrameDiscardCause::PathClosed, "path_closed"),
        (FrameDiscardCause::PublishedLate, "published_late"),
        (FrameDiscardCause::TimestampNotNewer, "timestamp_not_newer"),
    ] {
        assert_eq!(serde_json::to_value(cause).unwrap(), name);
    }
}

#[test]
fn lan_share_phase_words_are_frozen() {
    for (phase, name) in [
        (LanSharePhase::Off, "off"),
        (LanSharePhase::Serving, "serving"),
        (LanSharePhase::WaitingForRecording, "waiting_for_recording"),
    ] {
        assert_eq!(serde_json::to_value(phase).unwrap(), name);
        let back: LanSharePhase = serde_json::from_value(serde_json::json!(name)).unwrap();
        assert_eq!(back, phase, "слово `{name}` читается обратно в ту же фазу");
    }
}

/// Строка события, как её пишет журнал, читается обратно в те же фазу и счётчики вместе с меткой времени.
#[test]
fn lan_share_line_reads_back_with_its_timestamp() {
    let line = line_of(BaseRecord::Event(EventRecord::lan_share(
        LanSharePhase::WaitingForRecording,
        3,
        7_000_000_000,
    )));
    let (timestamp_ns, state) = LanShareState::parse_line(line.trim_end()).unwrap();
    assert_eq!(timestamp_ns, 42);
    assert_eq!(
        state,
        LanShareState {
            phase: LanSharePhase::WaitingForRecording,
            connections: 3,
            bytes_sent: 7_000_000_000,
        }
    );
}

#[test]
fn lan_share_line_with_an_unknown_phase_or_a_missing_field_is_rejected() {
    let unknown_phase =
        r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"paused","connections":1,"bytes_sent":5}"#;
    let missing_phase = r#"{"t":42,"n":7,"k":"event","event":"lan_share","connections":1,"bytes_sent":5}"#;
    let missing_connections = r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"serving","bytes_sent":5}"#;
    let missing_bytes = r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"serving","connections":1}"#;
    let negative_connections =
        r#"{"t":42,"n":7,"k":"event","event":"lan_share","phase":"serving","connections":-1,"bytes_sent":5}"#;
    for (line, reason) in [
        (unknown_phase, "paused"),
        (missing_phase, "phase"),
        (missing_connections, "connections"),
        (missing_bytes, "bytes_sent"),
        (negative_connections, "invalid value"),
    ] {
        match LanShareState::parse_line(line) {
            Err(LanShareParseError::Malformed(error)) => {
                assert!(error.to_string().contains(reason), "{line}: {error}");
            }
            other => panic!("{line}: ждали Malformed, получили {other:?}"),
        }
    }
}

#[test]
fn lan_share_parser_does_not_take_other_records_for_its_own() {
    let other_event = line_of(BaseRecord::Event(EventRecord::frame_discarded(
        1,
        2,
        FrameDiscardPlace::VideoIntake,
        FrameDiscardCause::PathClosed,
    )));
    match LanShareState::parse_line(other_event.trim_end()) {
        Err(LanShareParseError::NotLanShare { kind, event }) => {
            assert_eq!((kind.as_str(), event.as_deref()), ("event", Some("frame_discarded")));
        }
        other => panic!("ждали NotLanShare, получили {other:?}"),
    }
    let action = r#"{"t":42,"n":7,"k":"action","action":"record_start"}"#;
    match LanShareState::parse_line(action) {
        Err(LanShareParseError::NotLanShare { kind, event }) => {
            assert_eq!((kind.as_str(), event), ("action", None));
        }
        other => panic!("ждали NotLanShare, получили {other:?}"),
    }
}

#[test]
fn journal_own_events_have_exact_lines() {
    assert_line(
        QueuedRecord::journal_event(JournalOwnEvent::JournalRecordsLost {
            count: 12,
            lane: LossLane::Base,
            detail: Box::new(LostRecordsDetail::none()),
        }),
        r#"{"t":42,"n":7,"k":"event","event":"journal_records_lost","count":12}"#,
    );
    // Потеря полосы сводок — то же событие с пометкой полосы (расширение схемы 1, версия не меняется).
    assert_line(
        QueuedRecord::journal_event(JournalOwnEvent::JournalRecordsLost {
            count: 3,
            lane: LossLane::Summary,
            detail: Box::new(LostRecordsDetail::none()),
        }),
        r#"{"t":42,"n":7,"k":"event","event":"journal_records_lost","count":3,"lane":"summary"}"#,
    );
    assert_line(
        QueuedRecord::journal_event(JournalOwnEvent::Panic {
            thread: "render".to_owned(),
            message: "boom \"x\"".to_owned(),
        }),
        r#"{"t":42,"n":7,"k":"event","event":"panic","thread":"render","message":"boom \"x\""}"#,
    );
}

#[test]
fn every_action_has_exact_line() {
    let cases: Vec<(ActionRecord, &str)> = vec![
        (
            ActionRecord::RecordStart { boundary_ns: Some(5) },
            r#"{"t":42,"n":7,"k":"action","action":"record_start","boundary_ns":5}"#,
        ),
        (
            ActionRecord::RecordPause { boundary_ns: None },
            r#"{"t":42,"n":7,"k":"action","action":"record_pause"}"#,
        ),
        (
            ActionRecord::RecordResume { boundary_ns: Some(6) },
            r#"{"t":42,"n":7,"k":"action","action":"record_resume","boundary_ns":6}"#,
        ),
        (
            ActionRecord::RecordStop { boundary_ns: None },
            r#"{"t":42,"n":7,"k":"action","action":"record_stop"}"#,
        ),
        (
            ActionRecord::PhotoInRecording,
            r#"{"t":42,"n":7,"k":"action","action":"photo_in_recording"}"#,
        ),
        (
            ActionRecord::Zoom { ratio: 2.5 },
            r#"{"t":42,"n":7,"k":"action","action":"zoom","ratio":2.5}"#,
        ),
        (
            ActionRecord::LensSwitched {
                camera: StaticLabel::new("ultra_wide"),
            },
            r#"{"t":42,"n":7,"k":"action","action":"lens_switched","camera":"ultra_wide"}"#,
        ),
        (
            ActionRecord::CameraStreamInactive,
            r#"{"t":42,"n":7,"k":"action","action":"camera_stream_inactive"}"#,
        ),
        (
            ActionRecord::FirstLiveFrame {
                facing: CameraFacing::Front,
            },
            r#"{"t":42,"n":7,"k":"action","action":"first_live_frame","facing":"front"}"#,
        ),
    ];
    for (action, expected) in cases {
        let text = line_of(BaseRecord::Action(action));
        assert_eq!(text, format!("{expected}\n"));
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["action"], action.name());
    }
}

#[test]
fn facing_names_are_frozen() {
    assert_eq!(serde_json::to_value(CameraFacing::Back).unwrap(), "back");
    assert_eq!(serde_json::to_value(CameraFacing::External).unwrap(), "external");
}

#[test]
fn queued_records_report_kind_and_event_names() {
    let event: QueuedRecord = BaseRecord::Event(EventRecord::EncoderLost).into();
    assert_eq!((event.kind_name(), event.event_name()), ("event", Some("encoder_lost")));
    let action: QueuedRecord = BaseRecord::Action(ActionRecord::PhotoInRecording).into();
    assert_eq!((action.kind_name(), action.event_name()), ("action", None));
    let probe = QueuedRecord::Probe(ProbeLine::Probe(ProbeRecord { value: 1 }));
    assert_line(probe, r#"{"t":42,"n":7,"k":"probe","value":1}"#);
}

#[test]
fn line_is_appended_after_existing_content() {
    // Строка дописывается к уже лежащему в буфере содержимому, а не затирает его.
    let mut buffer = b"previous\n".to_vec();
    let stamped = StampedRecord {
        timestamp_ns: 1,
        ordinal: JournalOrdinal::from_raw(2),
        record: BaseRecord::Action(ActionRecord::PhotoInRecording).into(),
    };
    append_json_line(&stamped, &mut buffer).unwrap();
    assert_eq!(
        String::from_utf8(buffer).unwrap(),
        "previous\n{\"t\":1,\"n\":2,\"k\":\"action\",\"action\":\"photo_in_recording\"}\n"
    );
}
