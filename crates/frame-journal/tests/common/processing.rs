//! Образцы записей слоёв `denoise` и `processing_zoom` для интеграционных тестов (только публичный API crate-а).

use frame_journal::record::{
    DenoiseAlignModel, DenoiseAlignRecord, DenoiseAlignStatus, DenoiseAlignTile, DenoiseAlignTiles,
    DenoiseAnchorMissing, DenoiseContext, DenoiseFold, DenoiseFoldAlignment, DenoiseFrameRecord, DenoiseHistory,
    DenoiseKnobs, DenoiseLayersOn, DenoiseNoise, DenoiseNoiseSource, DenoiseOutcome, DenoisePlannedGpuMode,
    DenoisePolicy, DenoisePolicyState, DenoiseResetCause, DenoiseRestart, DenoiseRestartReason, DenoiseSpatialKnobs,
    DenoiseSpatialMode, DenoiseStrength, DenoiseTemporalKnobs, DenoiseTileStatus, InlineText, LookFingerprint,
    ParamChange, ParamChangeSet, ProcessingParamsCause, ProcessingParamsRecord, ProcessingStage, ProcessingStageSet,
    StaticLabel, StreamChangeCause, StreamChangeRecord, ZoomPlanChangedRecord, ZoomPlanKind, ZoomPlanRecord,
    ZoomPlanSource, ZoomSampling,
};

/// `denoise_frame` сложенного кадра `seq`: политика продукта 1080p60 (цветовой слой 3×3), модель из таблицы устройства.
pub fn folded_frame(seq: u64) -> DenoiseFrameRecord {
    DenoiseFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        slot: (seq % 4) as u32,
        policy: DenoisePolicy {
            state: DenoisePolicyState::Active,
            context: DenoiseContext::Video1080p,
            strength: DenoiseStrength::Standard,
            layers: DenoiseLayersOn {
                hot_pixels: true,
                temporal: true,
                alignment: true,
                spatial: DenoiseSpatialMode::ChromaHalf3x3,
            },
        },
        outcome: DenoiseOutcome::Folded,
        restart: None,
        refusal: None,
        fold: Some(DenoiseFold {
            alignment: DenoiseFoldAlignment::Motion,
            expected_error_px: Some(0.25),
            skipped_frames: 0,
            grid_carry: false,
            carried_frames: None,
            soft_rebase: false,
            keyframe_promoted: false,
        }),
        history: DenoiseHistory {
            frames_held: 5,
            limit: 8,
        },
        planned_gpu_mode: Some(DenoisePlannedGpuMode::Fold),
        noise: DenoiseNoise {
            source: DenoiseNoiseSource::DeviceTable,
            iso: Some(400),
            exposure_ns: Some(8_000_000),
            shot: Some([0.5, 0.25, 0.25, 0.5]),
            read: Some([1.0, 2.0, 2.0, 1.0]),
            averaging_factor: Some(0.75),
        },
        knobs: DenoiseKnobs {
            temporal: DenoiseTemporalKnobs {
                strength: 0.75,
                strictness_sigmas: 3.0,
                shadow_strictness: 1.5,
                shadow_level: 0.125,
            },
            spatial: Some(DenoiseSpatialKnobs {
                luma: 0.5,
                chroma: 1.0,
                shadow_boost: 0.25,
                fresh_boost: 0.5,
                detail_preserve: 0.75,
            }),
        },
    }
}

/// `denoise_frame` перезапуска по запросу сброса: без сложения, с причиной запроса и фактом «нет опоры».
pub fn restarted_frame(seq: u64) -> DenoiseFrameRecord {
    let mut record = folded_frame(seq);
    record.outcome = DenoiseOutcome::Restarted;
    record.fold = None;
    record.planned_gpu_mode = Some(DenoisePlannedGpuMode::Restart);
    record.history.frames_held = 0;
    record.restart = Some(DenoiseRestart {
        reason: DenoiseRestartReason::Requested,
        cause: Some(DenoiseResetCause::RecreatedNewExtent),
        motion: None,
        anchor_missing: Some(DenoiseAnchorMissing::GpuFallbackReset),
        expected_error_px: None,
        tolerance_px: None,
        no_model: None,
    });
    record
}

/// Плитка разных состояний: номер `index` виден в сдвиге.
pub fn tile(index: usize) -> DenoiseAlignTile {
    DenoiseAlignTile {
        status: if index.is_multiple_of(2) {
            DenoiseTileStatus::Converged
        } else {
            DenoiseTileStatus::NoTextureTarget
        },
        offset_px: [index as f32, -(index as f32) - 0.5],
        gain: 1.0,
        bias: 0.0,
    }
}

/// `denoise_align` с `tile_count` плитками (0 — копию плиток не снимали).
pub fn align(seq: u64, tile_count: usize) -> DenoiseAlignRecord {
    let tiles: Vec<DenoiseAlignTile> = (0..tile_count).map(tile).collect();
    DenoiseAlignRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        slot: (seq % 4) as u32,
        status: DenoiseAlignStatus::AppliedImageFit,
        model: DenoiseAlignModel::Affine,
        usable_tiles: 20,
        inlier_tiles: 18,
        attempted_tiles: 24,
        required_inliers: 8,
        residual_px: 0.125,
        expected_error_px: 0.25,
        soft_rebase: false,
        promoted_keyframe: false,
        model_f_ratio: Some(4.5),
        model_rss_perspective: Some(0.75),
        frame_to_anchor: [[1.0, 0.0, 2.5], [0.0, 1.0, -1.5], [0.0, 0.0, 1.0]],
        tile_grid: [6, 4],
        tiles: (tile_count > 0).then(|| DenoiseAlignTiles::new(&tiles).unwrap()),
    }
}

/// `processing_params` кадра `seq`: изменились белая и подтяжка экспозиции.
pub fn params(seq: u64) -> ProcessingParamsRecord {
    ProcessingParamsRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        cause: ProcessingParamsCause::Resolved,
        changed: [ParamChange::White, ParamChange::ExposureGain]
            .into_iter()
            .collect::<ParamChangeSet>(),
        white_xy: [0.3127, 0.329],
        wb_gains: [2.0, 1.0, 1.5],
        black: [64.0, 64.0, 64.0, 64.0],
        white_level: 1023.0,
        ccm: [1.5, -0.25, -0.25, -0.5, 1.75, -0.25, 0.0, -0.5, 1.5],
        gamut: StaticLabel::new("display_p3"),
        output_profile: StaticLabel::new("sdr_video"),
        tone_base: StaticLabel::new("filmic"),
        exposure_gain: 1.0,
        lens_shading: StaticLabel::new("map"),
        // Продуктовый набор без виньетирования и таблицы вида (нет калибровки, вид без LUT).
        stages: ProcessingStage::ALL
            .into_iter()
            .filter(|stage| !matches!(stage, ProcessingStage::LensShading | ProcessingStage::LookLut))
            .collect::<ProcessingStageSet>(),
        look_fingerprint: LookFingerprint(0x00ab_cdef_0123_4567),
    }
}

/// `zoom_plan` кадра `seq`: чёткий план, усреднение по площади.
pub fn zoom_plan(seq: u64) -> ZoomPlanRecord {
    ZoomPlanRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        kind: ZoomPlanKind::Sharp,
        source: ZoomPlanSource::IngestBook,
        sampling: ZoomSampling::AreaBox,
        crop: [256.0, 192.0, 3520.0, 2640.0],
        output_cells: [960, 540],
        read_step_milli: 1_833,
        zoom: 1.5,
        switches: 3,
    }
}

/// `zoom_plan_changed`: широкий → чёткий.
pub fn zoom_plan_changed(seq: u64) -> ZoomPlanChangedRecord {
    ZoomPlanChangedRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        from: ZoomPlanKind::Wide,
        to: ZoomPlanKind::Sharp,
        switches: 3,
    }
}

/// `stream_change` нового паспорта: первый кадр нового поколения известен.
pub fn stream_change_new_passport() -> StreamChangeRecord {
    StreamChangeRecord {
        generation: 4,
        camera: Some(InlineText::new("2").unwrap()),
        cause: StreamChangeCause::NewPassport,
        seq: Some(77),
        sensor_ns: Some(77_000),
    }
}

/// `stream_change` неактивного потока: ни кадра, ни камеры.
pub fn stream_change_inactive() -> StreamChangeRecord {
    StreamChangeRecord {
        generation: 5,
        camera: None,
        cause: StreamChangeCause::StreamInactive,
        seq: None,
        sensor_ns: None,
    }
}
