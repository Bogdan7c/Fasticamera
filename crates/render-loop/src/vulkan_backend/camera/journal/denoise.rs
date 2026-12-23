//! Записи слоя «Denoise & Motion» потока рендера (flight-recorder, сессия 04): `denoise_frame`, `denoise_align` и
//! события основы `denoise_reset`, `denoise_gpu_reset`.
//!
//! # Две правды о кадре (E35)
//! * решение процессора (сложить, начать заново и почему) пишется ПОСЛЕ успешной отправки шага
//!   ([`RenderJournal::note_denoise_submitted`]): неотправленный кадр откатывается и записи не оставляет;
//! * вердикт GPU-решателя совмещения известен только после fence слота, через 1–3 кадра: его пишет
//!   [`RenderJournal::note_denoise_align_collected`] с тем же ключом кадра (ключ берётся у учёта шагов).
//!
//! # Правила
//! * событие основы `denoise_reset` пишется на КАЖДЫЙ CPU-перезапуск памяти при любом наборе слоёв (E36); запись слоя
//!   `denoise_frame` — только при включённом слое: слой выключен — запись не собирается;
//! * причина сброса берётся из запроса, сохранённого проходом для этого кадра, а не из учёта (E37): учёт сводит
//!   несколько запросов в один и прячет причину за «первым кадром»;
//! * журнал только наблюдает (E10); словарей `denoise-model` журнал не знает — перевод в метки здесь.

use camera_motion::{MotionConfig, NoMotionReason};
use denoise_model::{
    FoldAlignment, FusedSpatialMode, MemoryResetCause, NoiseCheckParams, NoiseThresholds, RestartReason,
    ViewfinderPolicyState, spatial::SpatialParams,
};
use denoise_vulkan::{FusedOutcome, TemporalRefusal};
use frame_journal::record::{
    AlignmentFate, BaseRecord, DenoiseAlignModel, DenoiseAlignRecord, DenoiseAlignStatus, DenoiseAlignTile,
    DenoiseAlignTiles, DenoiseAnchorMissing, DenoiseContext, DenoiseFold, DenoiseFoldAlignment, DenoiseFrameRecord,
    DenoiseHistory, DenoiseKnobs, DenoiseLayersOn, DenoiseNoise, DenoiseNoiseSource, DenoiseOutcome,
    DenoisePlannedGpuMode, DenoisePolicy, DenoisePolicyState, DenoiseRecord, DenoiseResetCause, DenoiseRestart,
    DenoiseRestartReason, DenoiseSpatialKnobs, DenoiseSpatialMode, DenoiseStrength, DenoiseTemporalKnobs,
    DenoiseTileStatus, EventRecord, ProcessingRecordError, StaticLabel,
};
use motion_vulkan::{InlineAlignModel, InlineAlignStatus, InlineTileResult, InlineTileStatus};
use noise_model::{NoModelReason, NoiseModelProvenance};

use super::RenderJournal;
use super::steps::{StepKey, ring_slot_number};
use crate::viewfinder::AwbFrameIdentity;
use crate::vulkan_backend::camera::pipelines::motion_bridge::{AlignOutcome, AnchorGap};
use crate::vulkan_backend::camera::pipelines::viewfinder_denoise::{
    BypassedDenoiseFrame, DenoiseFactsWish, DenoiserRecreation, SubmittedDenoise, SubmittedDenoiseFrame,
};
use crate::vulkan_backend::camera::video_path::step_ring::StepSlot;

impl RenderJournal {
    /// Нужны ли проходу шумодава факты отправленного кадра: журнал включён — да (событие сброса основы пишется всегда,
    /// запись слоя — если слой включён; лишнего перевода в записи при выключенном слое нет, он лениво внутри `emit_*`).
    pub(in crate::vulkan_backend::camera) fn denoise_facts_wish(&self) -> DenoiseFactsWish {
        if self.is_active() {
            DenoiseFactsWish::Wanted
        } else {
            DenoiseFactsWish::NotWanted
        }
    }

    /// Шаг видео отправлен, шумодав сообщил итог кадра: событие `denoise_reset` (каждый CPU-перезапуск памяти) и
    /// запись `denoise_frame` слоя.
    pub(in crate::vulkan_backend::camera) fn note_denoise_submitted(
        &self,
        frame: AwbFrameIdentity,
        slot: StepSlot,
        submitted: &SubmittedDenoise,
    ) {
        let key = StepKey {
            sequence: frame.sequence,
            sensor_timestamp_ns: frame.sensor_timestamp_nanos,
            ring_slot: ring_slot_number(slot),
        };
        match submitted {
            SubmittedDenoise::Frame(facts) => {
                // Вход шумодава: что кольцо гироскопа отдало этому кадру (при любых слоях журнала, FR108).
                self.note_denoise_gyro_delivery(key, facts.recorded.prepared.gyro_delivery);
                if let Some(restart) = RestartFacts::of(facts) {
                    self.sink.emit_base(|| {
                        BaseRecord::Event(EventRecord::DenoiseReset {
                            seq: key.sequence,
                            sensor_ns: key.sensor_timestamp_ns,
                            reason: restart.reason,
                            cause: restart.cause,
                        })
                    });
                }
                self.sink
                    .emit_denoise(|| Ok(DenoiseRecord::DenoiseFrame(processed_frame_record(key, facts))));
            }
            SubmittedDenoise::Bypassed(facts) => {
                self.sink
                    .emit_denoise(|| Ok(DenoiseRecord::DenoiseFrame(bypassed_frame_record(key, facts))));
            }
        }
    }

    /// Слот собран после fence: вердикт GPU-решателя совмещения этого слота (`None` — решатель не работал).
    /// Ключ шага слота забирается ВСЕГДА, иначе он дожил бы до чужого кадра.
    ///
    /// GPU-сброс — событие основы (при любом наборе слоёв); запись `denoise_align` — слоя. `fate` — что мост сделал с
    /// вердиктом: сброс пишется только если он действительно выполнен (вердикт по уже снятой опоре ничего не
    /// сбрасывает, хоть решатель и просил).
    pub(in crate::vulkan_backend::camera) fn note_denoise_align_collected(
        &mut self,
        resource_slot: usize,
        outcome: Option<AlignOutcome>,
        fate: AlignmentFate,
    ) {
        let key = self.steps.claim_for_denoise_align(resource_slot);
        let (Some(key), Some(outcome)) = (key, outcome) else {
            return;
        };
        let verdict = outcome.verdict;
        if fate == AlignmentFate::AnchorReset {
            self.sink.emit_base(|| {
                BaseRecord::Event(EventRecord::DenoiseGpuReset {
                    seq: key.sequence,
                    sensor_ns: key.sensor_timestamp_ns,
                    usable_tiles: verdict.usable_tiles,
                    inlier_tiles: verdict.inlier_tiles,
                    required_inliers: verdict.required_inliers,
                })
            });
        }
        self.sink
            .emit_denoise(|| align_record(key, &outcome).map(DenoiseRecord::DenoiseAlign));
    }
}

/// Почему и из-за чего память начата заново (общие для события основы и записи слоя).
struct RestartFacts {
    reason: DenoiseRestartReason,
    cause: Option<DenoiseResetCause>,
}

impl RestartFacts {
    /// `None` — кадр память не перезапускал.
    fn of(facts: &SubmittedDenoiseFrame) -> Option<Self> {
        let FusedOutcome::Restarted { reason, .. } = &facts.outcome else {
            return None;
        };
        Some(Self {
            reason: restart_reason_of(reason),
            cause: reset_cause_of(facts, reason),
        })
    }
}

/// Причина сброса для журнала: пересоздание шумодава (память пуста потому, что шумодав новый), иначе запрос сброса,
/// сохранённый для этого кадра, иначе (сброс шёл мимо запроса прохода, например новая видеоцепочка) — причина из
/// учёта. Для остальных причин перезапуска причины сброса нет.
fn reset_cause_of(facts: &SubmittedDenoiseFrame, reason: &RestartReason) -> Option<DenoiseResetCause> {
    if let Some(recreation) = facts.recorded.recreation {
        return Some(match recreation {
            DenoiserRecreation::NewExtent => DenoiseResetCause::RecreatedNewExtent,
            DenoiserRecreation::AfterVramRelease => DenoiseResetCause::RecreatedAfterVramRelease,
        });
    }
    match (facts.explicit_reset, reason) {
        (Some(request), _) => Some(reset_cause(request)),
        (None, RestartReason::Requested(ledger_cause)) => Some(reset_cause(*ledger_cause)),
        (None, _) => None,
    }
}

fn restart_reason_of(reason: &RestartReason) -> DenoiseRestartReason {
    match reason {
        RestartReason::FirstFrame => DenoiseRestartReason::FirstFrame,
        RestartReason::Requested(_) => DenoiseRestartReason::Requested,
        RestartReason::StreamChanged => DenoiseRestartReason::StreamChanged,
        RestartReason::OutOfOrder { .. } => DenoiseRestartReason::OutOfOrder,
        RestartReason::NoNoiseModel(_) => DenoiseRestartReason::NoNoiseModel,
        RestartReason::ExposureUnreported => DenoiseRestartReason::ExposureUnreported,
        RestartReason::MotionUnavailable(_) => DenoiseRestartReason::MotionUnavailable,
        RestartReason::MotionUnreliable { .. } => DenoiseRestartReason::MotionUnreliable,
    }
}

fn reset_cause(cause: MemoryResetCause) -> DenoiseResetCause {
    match cause {
        MemoryResetCause::Seek => DenoiseResetCause::Seek,
        MemoryResetCause::Reenabled => DenoiseResetCause::Reenabled,
        MemoryResetCause::LensChanged => DenoiseResetCause::LensChanged,
        MemoryResetCause::ModeChanged => DenoiseResetCause::ModeChanged,
        MemoryResetCause::StreamRestarted => DenoiseResetCause::StreamRestarted,
        MemoryResetCause::ReturnedFromBackground => DenoiseResetCause::ReturnedFromBackground,
        MemoryResetCause::SurfaceLost => DenoiseResetCause::SurfaceLost,
        MemoryResetCause::ProcessingFailed => DenoiseResetCause::ProcessingFailed,
        MemoryResetCause::Explicit => DenoiseResetCause::Explicit,
        MemoryResetCause::SceneStart => DenoiseResetCause::SceneStart,
    }
}

/// Запись `denoise_frame` кадра, обработанного шумодавом.
fn processed_frame_record(key: StepKey, facts: &SubmittedDenoiseFrame) -> DenoiseFrameRecord {
    let recorded = &facts.recorded;
    let restart = match &facts.outcome {
        FusedOutcome::Restarted { reason, .. } => Some(restart_record(facts, reason)),
        _ => None,
    };
    let refusal = match &facts.outcome {
        FusedOutcome::Refused(refusal) => Some(refusal_label(refusal)),
        _ => None,
    };
    let fold = match &facts.outcome {
        FusedOutcome::Folded {
            alignment,
            skipped_frames,
            ..
        } => Some(fold_record(facts, alignment, *skipped_frames)),
        _ => None,
    };
    // Режим GPU-прохода записывается только там, где проход действительно был запланирован: у отказа, сбоя и «кадра ещё
    // нет» GPU-прохода временного слоя нет, и ложное «fold» читателя журнала обмануло бы.
    let planned_gpu_mode = match (&facts.outcome, recorded.soft_rebase) {
        (FusedOutcome::Restarted { .. }, _) => Some(DenoisePlannedGpuMode::Restart),
        (FusedOutcome::Folded { .. }, true) => Some(DenoisePlannedGpuMode::Rebase),
        (FusedOutcome::Folded { .. }, false) => Some(DenoisePlannedGpuMode::Fold),
        (FusedOutcome::NoFrameYet | FusedOutcome::Refused(_) | FusedOutcome::Failed, _) => None,
    };
    DenoiseFrameRecord {
        seq: key.sequence,
        sensor_ns: key.sensor_timestamp_ns,
        slot: key.ring_slot,
        policy: policy_record(
            recorded.policy_state,
            recorded.context,
            recorded.strength,
            recorded.layers,
        ),
        outcome: outcome_of(&facts.outcome),
        restart,
        refusal,
        fold,
        history: DenoiseHistory {
            frames_held: u32::try_from(facts.frames_held).unwrap_or(u32::MAX),
            limit: limit_of(facts.history_limit),
        },
        planned_gpu_mode,
        noise: noise_record(facts),
        knobs: knobs_record(&facts.temporal_knobs, facts.spatial_params.as_ref()),
    }
}

/// Запись `denoise_frame` кадра, обошедшего шумодав: слоёв нет, памяти нет, поля, которых у такого кадра не бывает,
/// заполнены нейтральными значениями (режима GPU нет — `planned_gpu_mode` отсутствует).
fn bypassed_frame_record(key: StepKey, facts: &BypassedDenoiseFrame) -> DenoiseFrameRecord {
    DenoiseFrameRecord {
        seq: key.sequence,
        sensor_ns: key.sensor_timestamp_ns,
        slot: key.ring_slot,
        policy: policy_record(
            facts.policy_state,
            facts.context,
            facts.strength,
            denoise_model::ActiveDenoiseLayers::ALL_OFF,
        ),
        outcome: DenoiseOutcome::Bypassed,
        restart: None,
        refusal: None,
        fold: None,
        history: DenoiseHistory {
            frames_held: 0,
            limit: limit_of(facts.history_limit),
        },
        planned_gpu_mode: None,
        noise: DenoiseNoise {
            source: DenoiseNoiseSource::Unavailable,
            iso: None,
            exposure_ns: None,
            shot: None,
            read: None,
            averaging_factor: None,
        },
        knobs: knobs_record(&facts.temporal_knobs, None),
    }
}

fn policy_record(
    state: ViewfinderPolicyState,
    context: denoise_model::DenoiseContext,
    strength: denoise_model::DenoiseStrength,
    layers: denoise_model::ActiveDenoiseLayers,
) -> DenoisePolicy {
    DenoisePolicy {
        state: match state {
            ViewfinderPolicyState::Active => DenoisePolicyState::Active,
            ViewfinderPolicyState::DaylightBypass => DenoisePolicyState::DaylightBypass,
            ViewfinderPolicyState::BurstBypass => DenoisePolicyState::BurstBypass,
            ViewfinderPolicyState::ManualOff => DenoisePolicyState::ManualOff,
        },
        context: match context {
            denoise_model::DenoiseContext::Viewfinder => DenoiseContext::Viewfinder,
            denoise_model::DenoiseContext::StillSingle => DenoiseContext::StillSingle,
            denoise_model::DenoiseContext::StillBurst => DenoiseContext::StillBurst,
            denoise_model::DenoiseContext::Video1080p => DenoiseContext::Video1080p,
            denoise_model::DenoiseContext::Video4k30 => DenoiseContext::Video4k30,
            denoise_model::DenoiseContext::Video4k60 => DenoiseContext::Video4k60,
        },
        strength: match strength {
            denoise_model::DenoiseStrength::Light => DenoiseStrength::Light,
            denoise_model::DenoiseStrength::Standard => DenoiseStrength::Standard,
            denoise_model::DenoiseStrength::Strong => DenoiseStrength::Strong,
        },
        layers: DenoiseLayersOn {
            hot_pixels: layers.hot_pixels.is_enabled(),
            temporal: layers.temporal.is_enabled(),
            alignment: layers.uses_alignment(),
            spatial: match layers.spatial {
                FusedSpatialMode::Off => DenoiseSpatialMode::Off,
                FusedSpatialMode::Bilateral5x5 => DenoiseSpatialMode::Bilateral5x5,
                FusedSpatialMode::Bilateral3x3 => DenoiseSpatialMode::Bilateral3x3,
                FusedSpatialMode::ChromaOnlyHalfRes => DenoiseSpatialMode::ChromaHalf,
                FusedSpatialMode::ChromaOnlyHalfRes3x3 => DenoiseSpatialMode::ChromaHalf3x3,
            },
        },
    }
}

fn outcome_of(outcome: &FusedOutcome) -> DenoiseOutcome {
    match outcome {
        FusedOutcome::NoFrameYet => DenoiseOutcome::NoFrameYet,
        FusedOutcome::Restarted { .. } => DenoiseOutcome::Restarted,
        FusedOutcome::Folded { .. } => DenoiseOutcome::Folded,
        FusedOutcome::Refused(_) => DenoiseOutcome::Refused,
        FusedOutcome::Failed => DenoiseOutcome::Failed,
    }
}

fn restart_record(facts: &SubmittedDenoiseFrame, reason: &RestartReason) -> DenoiseRestart {
    let mut restart = DenoiseRestart {
        reason: restart_reason_of(reason),
        cause: reset_cause_of(facts, reason),
        motion: None,
        anchor_missing: None,
        expected_error_px: None,
        tolerance_px: None,
        no_model: None,
    };
    match reason {
        RestartReason::MotionUnavailable(why) => {
            restart.motion = Some(no_motion_label(why));
            restart.anchor_missing = facts.recorded.prepared.anchor_missing.map(anchor_missing_of);
        }
        RestartReason::MotionUnreliable {
            expected_error,
            tolerance,
        } => {
            restart.expected_error_px = Some(expected_error.pixels() as f32);
            restart.tolerance_px = Some(tolerance.pixels() as f32);
        }
        RestartReason::NoNoiseModel(why) => {
            restart.no_model = Some(no_model_label(why));
            // Кадр без модели шума сам называет, почему у него нет опоры (`noise_not_ready`): иначе причина доехала бы
            // только до следующего кадра, где модель уже готова, а опоры всё ещё нет.
            restart.anchor_missing = facts.recorded.prepared.anchor_missing.map(anchor_missing_of);
        }
        RestartReason::FirstFrame
        | RestartReason::Requested(_)
        | RestartReason::StreamChanged
        | RestartReason::OutOfOrder { .. }
        | RestartReason::ExposureUnreported => {}
    }
    restart
}

fn anchor_missing_of(gap: AnchorGap) -> DenoiseAnchorMissing {
    match gap {
        AnchorGap::GpuFallbackReset => DenoiseAnchorMissing::GpuFallbackReset,
        AnchorGap::AnchorRebuild => DenoiseAnchorMissing::AnchorRebuild,
        AnchorGap::NoiseNotReady => DenoiseAnchorMissing::NoiseNotReady,
        AnchorGap::NoGyroBase => DenoiseAnchorMissing::NoGyroBase,
    }
}

fn no_motion_label(reason: &NoMotionReason) -> StaticLabel {
    StaticLabel::new(match reason {
        NoMotionReason::DifferentStream => "different_stream",
        NoMotionReason::TargetNotAfterReference => "target_not_after_reference",
        NoMotionReason::TooLarge { .. } => "too_large",
        NoMotionReason::ExcessiveMotionBlur { .. } => "excessive_motion_blur",
        NoMotionReason::NoEvidence { .. } => "no_evidence",
    })
}

fn no_model_label(reason: &NoModelReason) -> StaticLabel {
    StaticLabel::new(match reason {
        NoModelReason::ProfileAbsent => "profile_absent",
        NoModelReason::ProfileRejected(_) => "profile_rejected",
        NoModelReason::CameraNotInTable => "camera_not_in_table",
        NoModelReason::IsoOutsideTable { .. } => "iso_outside_table",
    })
}

fn refusal_label(refusal: &TemporalRefusal) -> StaticLabel {
    StaticLabel::new(match refusal {
        TemporalRefusal::FactsMissing => "facts_missing",
        TemporalRefusal::FactsForAnotherFrame { .. } => "facts_for_another_frame",
        TemporalRefusal::ExtentMismatch { .. } => "extent_mismatch",
        TemporalRefusal::WrongPlaneLayout => "wrong_plane_layout",
        TemporalRefusal::NeighbourPlanesShared => "neighbour_planes_shared",
        TemporalRefusal::PlaneTooSmall { .. } => "plane_too_small",
        TemporalRefusal::FrameSlotOutOfRange { .. } => "frame_slot_out_of_range",
    })
}

fn fold_record(facts: &SubmittedDenoiseFrame, alignment: &FoldAlignment, skipped_frames: u64) -> DenoiseFold {
    let (alignment, expected_error_px) = match alignment {
        FoldAlignment::AssumedStatic => (DenoiseFoldAlignment::AssumedStatic, None),
        FoldAlignment::Motion { expected_error, .. } => {
            (DenoiseFoldAlignment::Motion, Some(expected_error.pixels() as f32))
        }
    };
    DenoiseFold {
        alignment,
        expected_error_px,
        skipped_frames: u32::try_from(skipped_frames).unwrap_or(u32::MAX),
        grid_carry: facts.grid_carry,
        carried_frames: facts
            .carried_frames
            .filter(|_| facts.grid_carry)
            .map(carried_frames_count),
        soft_rebase: facts.recorded.soft_rebase,
        keyframe_promoted: facts.keyframe_promoted,
    }
}

/// Предел веса накопления при переносе, кадров (целое: запись хранит счётчик кадров).
fn carried_frames_count(frames: f32) -> u32 {
    limit_of(frames)
}

/// Предел накопления для записи: целое число кадров (округление; нечисловое — 0).
fn limit_of(frames: f32) -> u32 {
    if frames.is_finite() && frames >= 0.0 {
        frames.round().min(u32::MAX as f32) as u32
    } else {
        0
    }
}

fn noise_record(facts: &SubmittedDenoiseFrame) -> DenoiseNoise {
    let recorded = &facts.recorded;
    let prepared = &recorded.prepared;
    let source = match prepared.noise_provenance {
        Some(NoiseModelProvenance::PhoneProfile) => DenoiseNoiseSource::PhoneProfile,
        Some(NoiseModelProvenance::DeviceTable { .. }) => DenoiseNoiseSource::DeviceTable,
        // Источник добавят в `noise-model` (перечисление открыто): до обновления словаря журнала он назван «нет модели»,
        // а числа ниже всё равно записаны.
        Some(_) | None => DenoiseNoiseSource::Unavailable,
    };
    // Коэффициенты модели кадра БЕЗ поправки на усреднение сетки превью (её делает шумодав внутри): поправка — рядом.
    let coefficients = match recorded.noise {
        NoiseThresholds::Ready(noise) => Some(noise.shader_coefficients()),
        NoiseThresholds::Unavailable(_) => None,
    };
    DenoiseNoise {
        source,
        iso: prepared.iso,
        exposure_ns: prepared.exposure_ns,
        shot: coefficients.map(|channels| channels.map(|channel| channel.shot)),
        read: coefficients.map(|channels| channels.map(|channel| channel.read)),
        averaging_factor: coefficients.and(recorded.averaging_factor).map(|factor| factor as f32),
    }
}

fn knobs_record(temporal: &NoiseCheckParams, spatial: Option<&SpatialParams>) -> DenoiseKnobs {
    DenoiseKnobs {
        temporal: DenoiseTemporalKnobs {
            strength: temporal.strength.value(),
            strictness_sigmas: temporal.strictness.sigmas(),
            shadow_strictness: temporal.shadow_strictness.multiplier(),
            shadow_level: temporal.shadow_level.fraction_of_white(),
        },
        spatial: spatial.map(|params| DenoiseSpatialKnobs {
            luma: params.luma_strength.value(),
            chroma: params.chroma_strength.value(),
            shadow_boost: params.shadow_boost.multiplier(),
            fresh_boost: params.fresh_boost.value(),
            detail_preserve: params.detail_preserve.value(),
        }),
    }
}

/// Запись `denoise_align`: вердикт решателя и (если копию снимали) результат каждой плитки. Сетка плиток записи — сетка
/// самой копии: что GPU реально посчитал, а не то, что считает конфиг; без копии — сетка конфига совмещения.
fn align_record(key: StepKey, outcome: &AlignOutcome) -> Result<DenoiseAlignRecord, ProcessingRecordError> {
    let verdict = &outcome.verdict;
    let (tile_grid, tiles) = match &outcome.tiles {
        Some(results) => {
            let (columns, rows) = results.grid();
            // Без промежуточной кучи: запись строится на каждом кадре слоя.
            (
                [columns, rows],
                Some(DenoiseAlignTiles::from_tiles(results.tiles().iter().map(tile_record))?),
            )
        }
        None => {
            let grid = MotionConfig::default().image;
            ([grid.tile_columns, grid.tile_rows], None)
        }
    };
    let matrix = verdict.frame_to_anchor;
    Ok(DenoiseAlignRecord {
        seq: key.sequence,
        sensor_ns: key.sensor_timestamp_ns,
        slot: key.ring_slot,
        status: match verdict.status {
            InlineAlignStatus::AppliedImageFit => DenoiseAlignStatus::AppliedImageFit,
            InlineAlignStatus::FallbackGyro => DenoiseAlignStatus::FallbackGyro,
            InlineAlignStatus::FallbackReset => DenoiseAlignStatus::FallbackReset,
        },
        model: match verdict.model {
            InlineAlignModel::None => DenoiseAlignModel::None,
            InlineAlignModel::Affine => DenoiseAlignModel::Affine,
            InlineAlignModel::Perspective => DenoiseAlignModel::Perspective,
            InlineAlignModel::Translation => DenoiseAlignModel::Translation,
        },
        usable_tiles: verdict.usable_tiles,
        inlier_tiles: verdict.inlier_tiles,
        attempted_tiles: verdict.attempted_tiles,
        required_inliers: verdict.required_inliers,
        residual_px: verdict.residual_px,
        expected_error_px: verdict.expected_error_px,
        soft_rebase: verdict.did_soft_rebase,
        promoted_keyframe: verdict.did_promote_kf,
        model_f_ratio: verdict.model_f_test.map(|test| test.f_ratio),
        model_rss_perspective: verdict.model_f_test.map(|test| test.rss_perspective_px2),
        frame_to_anchor: matrix.map(|row| row.map(|value| value as f32)),
        tile_grid,
        tiles,
    })
}

/// Одна плитка совмещения в запись: статус переводится явным `match` (словарь `motion-vulkan` журналу неизвестен).
fn tile_record(tile: &InlineTileResult) -> DenoiseAlignTile {
    DenoiseAlignTile {
        status: match tile.status {
            InlineTileStatus::Converged => DenoiseTileStatus::Converged,
            InlineTileStatus::NotConverged => DenoiseTileStatus::NotConverged,
            InlineTileStatus::Degenerate => DenoiseTileStatus::Degenerate,
            InlineTileStatus::Diverged => DenoiseTileStatus::Diverged,
            InlineTileStatus::LeftTheFrame => DenoiseTileStatus::LeftTheFrame,
            InlineTileStatus::NoTextureTarget => DenoiseTileStatus::NoTextureTarget,
            InlineTileStatus::NoTextureReference => DenoiseTileStatus::NoTextureReference,
        },
        offset_px: tile.offset_px,
        gain: tile.gain,
        bias: tile.bias,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vulkan_backend::camera::pipelines::viewfinder_denoise::{PreparedFrameFacts, RecordedFrameFacts};

    /// Каждый статус плитки `motion-vulkan` переводится явным `match` в статус журнала с ТОЙ ЖЕ меткой: словарь журнала
    /// и словарь решателя не расходятся молча.
    #[test]
    fn every_tile_status_keeps_its_label_through_the_journal_vocabulary() {
        let all = [
            InlineTileStatus::Converged,
            InlineTileStatus::NotConverged,
            InlineTileStatus::Degenerate,
            InlineTileStatus::Diverged,
            InlineTileStatus::LeftTheFrame,
            InlineTileStatus::NoTextureTarget,
            InlineTileStatus::NoTextureReference,
        ];
        for status in all {
            let tile = tile_record(&InlineTileResult {
                status,
                offset_px: [0.25, -0.5],
                gain: 1.5,
                bias: -2.0,
            });
            let journal_label = serde_json::to_value(tile.status).expect("статус сериализуется");
            assert_eq!(journal_label, status.name(), "{status:?}");
            assert_eq!((tile.offset_px, tile.gain, tile.bias), ([0.25, -0.5], 1.5, -2.0));
        }
    }

    fn facts_of_a_restart(reason: RestartReason, anchor_missing: Option<AnchorGap>) -> SubmittedDenoiseFrame {
        SubmittedDenoiseFrame {
            outcome: FusedOutcome::Restarted {
                reason,
                hot_enabled: true,
                spatial_mode: denoise_model::FusedSpatialMode::Off,
            },
            explicit_reset: None,
            grid_carry: false,
            keyframe_promoted: false,
            recorded: RecordedFrameFacts {
                prepared: PreparedFrameFacts {
                    noise_provenance: None,
                    iso: None,
                    exposure_ns: None,
                    anchor_missing,
                    gyro_delivery: None,
                },
                layers: denoise_model::ActiveDenoiseLayers::ALL_OFF,
                noise: NoiseThresholds::Unavailable(noise_model::NoModelReason::ProfileAbsent),
                averaging_factor: None,
                policy_state: ViewfinderPolicyState::Active,
                context: denoise_model::DenoiseContext::Video1080p,
                strength: denoise_model::DenoiseStrength::Standard,
                recreation: None,
                soft_rebase: false,
                carried_frames: None,
            },
            frames_held: 0,
            history_limit: 8.0,
            carried_frames: None,
            temporal_knobs: NoiseCheckParams::default(),
            spatial_params: None,
        }
    }

    /// Кадр без модели шума перезапускается с причиной `no_noise_model` и САМ называет, почему у него нет опоры
    /// (`noise_not_ready`); у перезапусков по другим причинам факта «нет опоры» в записи нет (он про ответ движения).
    #[test]
    fn the_no_noise_model_restart_names_the_noise_not_ready_anchor_gap_on_its_own_frame() {
        let reason = RestartReason::NoNoiseModel(noise_model::NoModelReason::ProfileAbsent);
        let facts = facts_of_a_restart(reason.clone(), Some(AnchorGap::NoiseNotReady));
        let restart = restart_record(&facts, &reason);
        assert_eq!(restart.reason, DenoiseRestartReason::NoNoiseModel);
        assert_eq!(restart.anchor_missing, Some(DenoiseAnchorMissing::NoiseNotReady));
        assert_eq!(
            restart.no_model.map(|label| label.as_str().to_owned()),
            Some("profile_absent".to_owned())
        );

        let without_gap = restart_record(&facts_of_a_restart(reason.clone(), None), &reason);
        assert_eq!(without_gap.anchor_missing, None, "причины нет — поля нет");
        let first_frame = restart_record(
            &facts_of_a_restart(RestartReason::FirstFrame, Some(AnchorGap::AnchorRebuild)),
            &RestartReason::FirstFrame,
        );
        assert_eq!(
            first_frame.anchor_missing, None,
            "первый кадр: факт «нет опоры» к нему не относится"
        );
    }
}
