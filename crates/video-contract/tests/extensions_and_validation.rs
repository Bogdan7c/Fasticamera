//! Граничные тесты валидации типов `video-contract` и обязательных заделов `VA1`–`VA7`.

#![allow(clippy::expect_used)]

use serde::Serialize;
use serde::de::DeserializeOwned;
use video_contract::*;

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) -> T {
    let text = serde_json::to_string(&value).expect("сериализация");
    serde_json::from_str(&text).expect("десериализация")
}

#[test]
fn validated_bitrate_sensitivity_and_audio_gain_bounds() {
    assert_eq!(ManualBitrateMbps::try_from(1).expect("min").value(), 1);
    assert_eq!(ManualBitrateMbps::try_from(220).expect("max").value(), 220);
    assert!(ManualBitrateMbps::try_from(0).is_err());
    assert!(ManualBitrateMbps::try_from(221).is_err());
    assert!(serde_json::from_str::<ManualBitrateMbps>("0").is_err());
    assert!(serde_json::from_str::<ManualBitrateMbps>("300").is_err());

    assert!(VideoBitrateKbps::new_kbps(999).is_err());
    assert_eq!(VideoBitrateKbps::new_kbps(1_000).expect("1 Mbps").as_bps(), 1_000_000);

    assert_eq!(StabilizationSensitivity::try_from(0).expect("0").value(), 0);
    assert_eq!(StabilizationSensitivity::try_from(100).expect("100").value(), 100);
    assert!(StabilizationSensitivity::try_from(101).is_err());
    assert!(serde_json::from_str::<StabilizationSensitivity>("101").is_err());

    // A1 (сессия 06): кривая реакции на быструю панораму и совместимость со старым JSON без поля.
    assert_eq!(PanResponseCurve::default(), PanResponseCurve::AdaptiveRelease);
    assert_eq!(round_trip(PanResponseCurve::LockedHold), PanResponseCurve::LockedHold);
    let legacy_json = r#"{"mode":"action","sensitivity":75}"#;
    let restored_legacy: StabilizationSettings = serde_json::from_str(legacy_json).expect("старый JSON");
    assert_eq!(restored_legacy.mode, StabilizationMode::Action);
    assert_eq!(restored_legacy.sensitivity.value(), 75);
    assert_eq!(restored_legacy.pan_response, PanResponseCurve::AdaptiveRelease);

    assert_eq!(AudioGainDb::try_from(-24).expect("-24").value(), -24);
    assert_eq!(AudioGainDb::try_from(24).expect("+24").value(), 24);
    assert!(AudioGainDb::try_from(-25).is_err());
    assert!(AudioGainDb::try_from(25).is_err());
    assert!(serde_json::from_str::<AudioGainDb>("25").is_err());
}

#[test]
fn storage_uri_and_free_space_thresholds_enforce_invariants() {
    assert!(UriRef::try_from(String::new()).is_err());
    assert!(UriRef::try_from("   ".to_owned()).is_err());
    assert!(UriRef::try_from("content://tree/bad\nline".to_owned()).is_err());
    assert!(UriRef::try_from("a".repeat(MAX_URI_REF_LEN + 1)).is_err());
    let valid_uri = UriRef::try_from("content://com.android.externalstorage.documents/tree/4E21-0000%3A".to_owned())
        .expect("валидный SAF URI");
    assert_eq!(round_trip(valid_uri.clone()), valid_uri);

    // Порог предупреждения по умолчанию = 5 ГиБ (решение A4), жёсткий автостоп = 1 ГиБ.
    let threshold = LowSpaceWarningThreshold::default();
    assert_eq!(threshold, LowSpaceWarningThreshold::Gb5);
    assert_eq!(
        threshold.evaluate_free_space(HARD_STOP_FREE_SPACE_BYTES),
        SpaceStatus::BelowHardStop
    );
    assert_eq!(
        threshold.evaluate_free_space(HARD_STOP_FREE_SPACE_BYTES + 1),
        SpaceStatus::LowWarning
    );
    assert_eq!(
        threshold.evaluate_free_space(threshold.as_bytes()),
        SpaceStatus::LowWarning
    );
    assert_eq!(threshold.evaluate_free_space(threshold.as_bytes() + 1), SpaceStatus::Ok);

    assert_eq!(Mp4MuxerBackend::default(), Mp4MuxerBackend::SystemMediaMuxer);
    assert_eq!(
        round_trip(Mp4MuxerBackend::RustIsomMuxer),
        Mp4MuxerBackend::RustIsomMuxer
    );

    // Резерв по A1: 1 ГиБ до ~858.99 Мбит/с, а при сверхвысоком битрейте растёт до 10 с потока.
    assert_eq!(
        effective_hard_stop_reserve_bytes(60_000_000),
        HARD_STOP_FREE_SPACE_BYTES
    );
    let huge_bitrate_bps = 1_600_000_000_u64; // 1.6 Гбит/с -> 10 с = 2 ГБ
    assert_eq!(effective_hard_stop_reserve_bytes(huge_bitrate_bps), 2_000_000_000);
}

#[test]
fn pip_geometry_and_coordinates_reject_nan_and_out_of_range() {
    assert!(NormalizedCoord::try_new(-0.01).is_err());
    assert!(NormalizedCoord::try_new(1.01).is_err());
    assert!(NormalizedCoord::try_new(f32::NAN).is_err());
    assert!(NormalizedCoord::try_new(f32::INFINITY).is_err());
    let neg_zero = NormalizedCoord::try_new(-0.0).expect("-0.0 допустим");
    assert!(!neg_zero.value().is_sign_negative(), "-0.0 нормализуется в +0.0");

    assert!(PipScale::try_new(0.17).is_err());
    assert!(PipScale::try_new(0.46).is_err());
    assert!(PipScale::try_new(f32::NAN).is_err());
    let pip = PipGeometry::default();
    assert_eq!(pip.aspect, PipAspectRatio::Card3x4);
    assert_eq!(round_trip(pip), pip);
    let match_frame_pip = PipGeometry {
        aspect: PipAspectRatio::MatchFrame,
        ..pip
    };
    assert_eq!(round_trip(match_frame_pip), match_frame_pip);
}

#[test]
fn va1_through_va7_contracts_round_trip_and_reject_invalid_values() {
    // VA1: Multi-exposure HDR и линейный диапазон > 1.0.
    let passport = VideoFrameMetadataPassport {
        exposure_group_id: 42,
        exposure_role: ExposureGroupRole::MultiExposureShort,
        dynamic_range: LinearDynamicRangeHint {
            preserve_above_one: true,
            headroom_stops: LinearHeadroomStops::try_new(2.5).expect("2.5 ступени"),
        },
    };
    assert_eq!(round_trip(passport), passport);
    assert!(LinearHeadroomStops::try_new(-0.1).is_err());
    assert!(LinearHeadroomStops::try_new(9.0).is_err());

    // VA2: Внешний узел (Hexagon DSP / HTP).
    let stage = ExternalVideoStageDescriptor {
        stage_id: StageId::try_from("hexagon-bokeh-v1".to_owned()).expect("валидный id"),
        insertion_point: ExternalStageInsertionPoint::PostIspLinear,
        input_buffer: ExternalBufferKind::AhbLinearRgba16f,
        output_buffer: ExternalBufferKind::AhbLinearRgba16f,
        sync_mode: ExternalSyncMode::ImportExportSyncFd,
    };
    assert_eq!(round_trip(stage.clone()), stage);
    assert!(StageId::try_from("bad/id".to_owned()).is_err());
    assert!(StageId::try_from(String::new()).is_err());

    // VA3: Фокус-трекинг.
    let focus_target = VideoFocusTargetSource::ExternalTracker {
        track_id: 7,
        confidence: NormalizedCoord::try_new(0.92).expect("уверенность"),
    };
    assert_eq!(round_trip(focus_target), focus_target);

    // VA4: Center Stage в 1080p.
    let framing = DynamicFramingCenter {
        active: FramingTrackToggle::On,
        center_x: NormalizedCoord::try_new(0.4).expect("x"),
        center_y: NormalizedCoord::try_new(0.6).expect("y"),
        zoom: FramingZoom::try_new(1.5).expect("zoom"),
    };
    assert_eq!(round_trip(framing), framing);
    assert!(FramingZoom::try_new(0.9).is_err());
    assert!(FramingZoom::try_new(5.0).is_err());

    // VA5: Телеметрия уровней звука (VU-meter).
    let levels = AudioLevelSnapshot::try_new([-6.0, -3.5], [-18.0, -14.0], AudioClipping::Clean).expect("валидно");
    assert_eq!(round_trip(levels), levels);
    assert!(!levels.is_clipped());
    // RMS выше пика должен отвергаться.
    assert!(AudioLevelSnapshot::try_new([-12.0, -6.0], [-5.0, -10.0], AudioClipping::Clean).is_err());
    assert!(
        serde_json::from_str::<AudioLevelSnapshot>(
            r#"{"peak_dbfs":[1.0,0.0],"rms_dbfs":[-10.0,-10.0],"clipped":false}"#
        )
        .is_err()
    );

    // VA6: Помощники видоискателя.
    let assistants = VideoAssistantFlags {
        manual_focus_overlay: AssistantOverlayToggle::On,
        zebra_ire: Some(ZebraThresholdIre::try_from(95).expect("95 IRE")),
        focus_peaking: AssistantOverlayToggle::On,
    };
    assert_eq!(round_trip(assistants), assistants);
    assert!(ZebraThresholdIre::try_from(69).is_err());
    assert!(ZebraThresholdIre::try_from(106).is_err());

    // VA7: Контейнер fMP4 и политика сегментации.
    let segment_policy = SegmentPolicy::SplitBySizeBytes {
        max_bytes: SegmentMaxBytes::new_bytes(3_500_000_000).expect("3.5 GB"),
    };
    assert_eq!(
        round_trip(ContainerFormat::FragmentedMp4),
        ContainerFormat::FragmentedMp4
    );
    assert_eq!(round_trip(segment_policy), segment_policy);
    assert!(SegmentMaxBytes::new_bytes(1024).is_err());

    // Zero-Copy телеметрия.
    let mut telemetry = VideoRecordingTelemetry::default();
    assert!(telemetry.is_zero_copy_clean());
    telemetry.cpu_video_frame_copies = 1;
    assert!(!telemetry.is_zero_copy_clean());
}
