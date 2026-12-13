//! Передняя стадия (`ViewfinderFrontPass` или `FusedDenoiser` + `InlineAlignmentSession`)
//! для работ [`super::VideoChainWork`] (`video_chain_16b` и `video_lut_parity`).

use std::time::Duration;

use ash::vk;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{HistorySampler, MemoryResetCause, NoiseCheckParams};
use denoise_vulkan::{
    DenoiseSummaryCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest, FusedDenoiser, FusedDenoiserConfig,
    FusedPipelineProfile, FusedRawConfig, FusedRawFrame, RawFrameSummaries,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::kit_test_support::read_storage_image_bytes;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::saturation::{DigestPart, Fnv1a64, PassTimeLog};
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_vulkan::normalized_plane::CleanedMosaic;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{
    GpuMemoryReport, PlaneShift, RawFrameHolder, SequenceConfig, ViewfinderCounters, ViewfinderSaturationConfig,
    synthesize_raw10, synthesize_sequence, synthetic_raw10_holder,
};
use isp_vulkan::video::{VideoPassTimes, VideoTimingCollect};
use isp_vulkan::viewfinder::front_pass::summary::FrontLevelsCollect;
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, ViewfinderFrontFrame, ViewfinderFrontPass,
    ViewfinderFrontPassConfig, ViewfinderGeometry,
};
use motion_vulkan::{InlineAlignStatus, InlineAlignmentSession};

use super::super::denoise_profile_work::record_with_optional_align;
use super::super::fused_work::{FailureSlot, find_span_duration, sequence_facts_for};
use super::super::screen_preview_work::scale_facts_for_preview;
use super::super::{SceneOverride, staged_work};
use crate::saturation_bench::catalog::{BenchInlineAlignment, DenoiseProfileGrid, VideoChainBenchDenoise};
use crate::saturation_bench::temporal_stage::adapter::{HISTORY_COUNTS_PART_LABEL, HISTORY_VALUES_PART_LABEL};
use crate::saturation_bench::temporal_stage::facts::temporal_facts;

pub(super) const ISP_ONLY_PASS_LABELS: [&str; 2] = ["front", "visp"];
pub(super) const FULL_CHAIN_PASS_LABELS: [&str; 11] = [
    "1a", "1b", "apyr", "adwn", "ahst", "alk", "aslv", "p2", "p3a", "p3b", "visp",
];

pub(super) enum VideoChainFront {
    FrontPass {
        front: Box<ViewfinderFrontPass>,
    },
    Fused {
        profile_grid: DenoiseProfileGrid,
        denoiser: Box<FusedDenoiser>,
        align_session: Option<Box<InlineAlignmentSession>>,
        sequence: SequenceConfig,
        alignment_tolerance_px: f64,
        anchor_shift_preview: PlaneShift,
        slot_used_solver: Vec<bool>,
    },
}

pub(super) struct BuiltFrontStage {
    pub(super) holders: Vec<Box<dyn RawFrameHolder>>,
    pub(super) raw_gpu_bytes: u64,
    pub(super) front: VideoChainFront,
    pub(super) pass_labels: &'static [&'static str],
}

impl VideoChainFront {
    pub(super) fn build(
        context: &GpuContext,
        config: &ViewfinderSaturationConfig,
        plan: &PreviewGridPlan,
        profile_grid: DenoiseProfileGrid,
        denoise: VideoChainBenchDenoise,
        scene: SceneOverride,
    ) -> Result<BuiltFrontStage, String> {
        let slots = config.isp.frame_slots;
        match denoise {
            VideoChainBenchDenoise::Off => {
                let raw = synthesize_raw10(config.frame_size, config.content, config.raw10_row_padding_bytes)
                    .map_err(|e| e.to_string())?;
                let bytes = raw.bytes.len() as u64;
                let holder = synthetic_raw10_holder(context, &raw).map_err(|e| e.to_string())?;
                let front = ViewfinderFrontPass::new(
                    context,
                    &ViewfinderFrontPassConfig {
                        frame_slots: slots,
                        awb_statistics: config.isp.awb_statistics,
                        lens_shading_map: config.isp.lens_shading_map,
                        largest_mosaic: config.isp.largest_mosaic,
                        output_storage: FrontPassOutputStorage::CellImageDn,
                        ..ViewfinderFrontPassConfig::default()
                    },
                )
                .map_err(|e| e.to_string())?;
                Ok(BuiltFrontStage {
                    holders: vec![holder],
                    raw_gpu_bytes: bytes,
                    front: VideoChainFront::FrontPass { front: Box::new(front) },
                    pass_labels: &ISP_ONLY_PASS_LABELS,
                })
            }
            VideoChainBenchDenoise::Active { spatial, align } => {
                let sequence = staged_work::stage_sequence(scene);
                sequence.validate().map_err(|e| e.to_string())?;
                let raw_frames = synthesize_sequence(&sequence, config.frame_size, config.raw10_row_padding_bytes)
                    .map_err(|e| e.to_string())?;
                let bytes = raw_frames.iter().map(|f| f.bytes.len() as u64).sum();
                let holders = raw_frames
                    .iter()
                    .map(|f| synthetic_raw10_holder(context, f))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                let capacity_extent = vk::Extent2D {
                    width: plan.capacity_cells.width * 2,
                    height: plan.capacity_cells.height * 2,
                };
                let temporal_params =
                    super::super::super::fused_stage::adapter::bench_temporal_params(HistorySampler::CatmullRom)?;
                let alignment_tolerance_px = temporal_params.alignment_tolerance.pixels();
                let denoiser = FusedDenoiser::new(
                    context,
                    &FusedDenoiserConfig {
                        extent: capacity_extent,
                        frame_slots: slots,
                        hot_enabled: true,
                        hot_params: HotPixelParams::default(),
                        static_defect_map: None,
                        temporal_knobs: NoiseCheckParams::default(),
                        temporal_params,
                        spatial_mode: spatial.into_model(),
                        spatial_params: SpatialParams::default(),
                        raw_support: Some(FusedRawConfig {
                            awb_statistics: config.isp.awb_statistics,
                            lens_shading_map: config.isp.lens_shading_map,
                            largest_mosaic: config.isp.largest_mosaic,
                        }),
                        pipeline_profile: FusedPipelineProfile::ViewfinderRaw,
                    },
                )
                .map_err(|e| e.to_string())?;
                let align_session = match align {
                    BenchInlineAlignment::On => Some(Box::new(
                        InlineAlignmentSession::new(context, slots).map_err(|e| e.to_string())?,
                    )),
                    BenchInlineAlignment::Off => None,
                };
                Ok(BuiltFrontStage {
                    holders,
                    raw_gpu_bytes: bytes,
                    front: VideoChainFront::Fused {
                        profile_grid,
                        denoiser: Box::new(denoiser),
                        align_session,
                        sequence,
                        alignment_tolerance_px,
                        anchor_shift_preview: PlaneShift::ZERO,
                        slot_used_solver: vec![false; slots],
                    },
                    pass_labels: &FULL_CHAIN_PASS_LABELS,
                })
            }
        }
    }

    pub(super) fn reset_state(&mut self) {
        if let Self::Fused {
            denoiser,
            align_session,
            anchor_shift_preview,
            slot_used_solver,
            ..
        } = self
        {
            denoiser.reset(MemoryResetCause::Explicit);
            if let Some(session) = align_session {
                session.clear_anchor();
            }
            *anchor_shift_preview = PlaneShift::ZERO;
            slot_used_solver.fill(false);
        }
    }

    pub(super) fn prepare_temporal(
        &mut self,
        plan: &PreviewGridPlan,
        frame_index: u64,
        stream: StreamGeneration,
    ) -> Result<PlaneShift, String> {
        match self {
            Self::FrontPass { .. } => Ok(PlaneShift::ZERO),
            Self::Fused { denoiser, sequence, .. } => {
                let seq_facts = scale_facts_for_preview(sequence_facts_for(sequence, frame_index, stream), plan);
                let cur_shift_preview = seq_facts.to_sequence_start;
                let temporal = temporal_facts(&seq_facts).map_err(|e| e.to_string())?;
                denoiser.prepare_frame(&temporal);
                Ok(cur_shift_preview)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "запись FrontPass или FusedDenoiser + InlineAlignment"
    )]
    pub(super) fn record<'a>(
        &'a mut self,
        cmd: vk::CommandBuffer,
        source: &MosaicSource,
        params: &IspParams,
        full_geometry: ViewfinderGeometry,
        plan: &PreviewGridPlan,
        awb_mode: FrontPassAwbMode,
        slot: usize,
        stream: StreamGeneration,
        frame_index: u64,
        cur_shift_preview: PlaneShift,
        summaries: RawFrameSummaries,
    ) -> Result<CleanedMosaic<'a>, String> {
        match self {
            Self::FrontPass { front } => {
                // Передний проход без шумодава стадий шумодава не имеет: такой запрос — ошибка строки, а не `Off`.
                if summaries.denoise != DenoiseSummaryRequest::Off {
                    return Err("сводки стадий шумодава запрошены у видеоцепочки без шумодава".to_owned());
                }
                front
                    .record_preview_grid_with_summary(
                        cmd,
                        &ViewfinderFrontFrame {
                            source,
                            params,
                            geometry: full_geometry,
                            awb_mode,
                            frame_slot: slot,
                            stream,
                            sequence: frame_index,
                        },
                        plan,
                        summaries.levels,
                    )
                    .map_err(|e| e.to_string())
            }
            Self::Fused {
                profile_grid,
                denoiser,
                align_session,
                anchor_shift_preview,
                slot_used_solver,
                alignment_tolerance_px,
                ..
            } => record_with_optional_align(
                *profile_grid,
                denoiser.as_mut(),
                align_session.as_deref_mut(),
                anchor_shift_preview,
                slot_used_solver,
                *alignment_tolerance_px,
                cmd,
                &FusedRawFrame {
                    source,
                    params,
                    geometry: full_geometry,
                    awb_mode,
                    frame_slot: slot,
                    stream,
                    sequence: frame_index,
                },
                plan,
                cur_shift_preview,
                summaries,
            ),
        }
    }

    /// Строит близнецы со сводкой уровней в проходе, который делает уровни (передний проход или первый проход шумодава).
    pub(super) fn ensure_levels_summary(&mut self) -> Result<(), String> {
        match self {
            Self::FrontPass { front } => front.ensure_levels_summary().map_err(|e| e.to_string()),
            Self::Fused { denoiser, .. } => denoiser.ensure_raw_levels_summary().map_err(|e| e.to_string()),
        }
    }

    /// Собирает сводку уровней слота после fence в приёмник.
    pub(super) fn collect_levels_summary(
        &mut self,
        slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<FrontLevelsCollect, String> {
        match self {
            Self::FrontPass { front } => front.collect_levels_summary(slot, readout).map_err(|e| e.to_string()),
            Self::Fused { denoiser, .. } => denoiser
                .collect_raw_levels_summary(slot, readout)
                .map_err(|e| e.to_string()),
        }
    }

    /// Проверяет сетку зон `grid` для кадра сетки превью `plan` (той же функцией, что и запись кадра) и строит близнецы
    /// стадий шумодава. Без шумодава (передний проход) — ошибка: сводок стадий там нет.
    pub(super) fn prepare_denoise_summaries(
        &mut self,
        grid: SummaryGrid,
        plan: &PreviewGridPlan,
    ) -> Result<(), String> {
        match self {
            Self::FrontPass { .. } => Err("сводки стадий шумодава невозможны у видеоцепочки без шумодава".to_owned()),
            Self::Fused { denoiser, .. } => {
                FusedDenoiser::check_denoise_summary_grid(grid, (plan.output_cells.width, plan.output_cells.height))
                    .map_err(|e| e.to_string())?;
                denoiser.ensure_denoise_summaries().map_err(|e| e.to_string())?;
                // Владелец, который «построил» и всё равно не показывает близнецов, — отказ сборки, а не успех.
                if denoiser.has_denoise_summaries() {
                    Ok(())
                } else {
                    Err("близнецы сводок шумодава не построены".to_owned())
                }
            }
        }
    }

    /// Собирает сводки стадий шумодава слота после fence И после `collect_raw_slot` в приёмники `readouts`.
    pub(super) fn collect_denoise_summaries(
        &mut self,
        slot: usize,
        readouts: &mut DenoiseSummaryReadouts,
    ) -> Result<DenoiseSummaryCollect, String> {
        match self {
            Self::FrontPass { .. } => Err("сводок стадий шумодава нет у видеоцепочки без шумодава".to_owned()),
            Self::Fused { denoiser, .. } => denoiser
                .collect_denoise_summaries(slot, readouts)
                .map_err(|e| e.to_string()),
        }
    }

    pub(super) fn collect_blocking(&mut self, slot: usize, last_awb: &mut Option<AwbStatistics>) -> Result<(), String> {
        match self {
            Self::FrontPass { front } => {
                let report = front.collect(slot).map_err(|e| e.to_string())?;
                if let Some(stats) = report.awb_statistics {
                    *last_awb = Some(stats);
                }
            }
            Self::Fused {
                denoiser,
                align_session,
                slot_used_solver,
                ..
            } => {
                let raw_report = denoiser.collect_raw_slot(slot).map_err(|e| e.to_string())?;
                if let Some(session) = align_session {
                    let align_report = session.collect_slot(slot).map_err(|e| e.to_string())?;
                    if slot_used_solver[slot]
                        && let Some(solver) = align_report.solver
                        && solver.status != InlineAlignStatus::AppliedImageFit
                    {
                        return Err(format!("inline alignment не сошёлся в прогреве/отпечатке: {solver:?}"));
                    }
                }
                if let Some(stats) = raw_report.awb_statistics {
                    *last_awb = Some(stats);
                }
            }
        }
        Ok(())
    }

    pub(super) fn collect_measured(
        &mut self,
        slot: usize,
        visp: VideoTimingCollect,
        counters: &mut ViewfinderCounters,
        last_awb: &mut Option<AwbStatistics>,
        times: &mut PassTimeLog,
        failure: &mut FailureSlot,
    ) {
        let visp_dur = match visp {
            VideoTimingCollect::Ready(VideoPassTimes { total_ms, .. }) => {
                Some(Duration::from_secs_f64((total_ms.max(0.0)) / 1000.0))
            }
            VideoTimingCollect::NotRecorded | VideoTimingCollect::NotReady => None,
        };
        match self {
            Self::FrontPass { front } => match (front.collect(slot), visp_dur) {
                (Ok(report), Some(visp_d)) => {
                    counters.frames_released += 1;
                    if let Some(stats) = report.awb_statistics {
                        counters.statistics_collected += 1;
                        *last_awb = Some(stats);
                    }
                    match find_span_duration(&report.front_gpu_time, "front-end") {
                        Some(front_d) => times.record_frame(&[front_d, visp_d]),
                        None => times.record_unmeasured_frame(),
                    }
                }
                (Err(e), _) => {
                    failure.note(e.to_string());
                }
                (Ok(_), None) => times.record_unmeasured_frame(),
            },
            Self::Fused {
                denoiser,
                align_session,
                slot_used_solver,
                ..
            } => {
                let raw = denoiser.collect_raw_slot(slot);
                let align = align_session.as_mut().map(|s| s.collect_slot(slot));
                match (raw, align, visp_dur) {
                    (Ok(raw), align_res, Some(visp_d)) => {
                        let align_durs = match align_res {
                            Some(Ok(report)) => {
                                if slot_used_solver[slot] {
                                    match report.solver {
                                        Some(solver) if solver.status == InlineAlignStatus::AppliedImageFit => {}
                                        Some(solver) => {
                                            failure.note(format!(
                                                "inline alignment не сошёлся на слоте {slot}: {solver:?}"
                                            ));
                                        }
                                        None => {
                                            failure.note(format!("нет диагностики решателя на слоте {slot}"));
                                        }
                                    }
                                }
                                report.stage_times_ms.map(|s| s.to_durations())
                            }
                            Some(Err(err)) => {
                                failure.note(err.to_string());
                                return;
                            }
                            None => Some([Duration::ZERO; 5]),
                        };
                        counters.frames_released += 1;
                        if let Some(stats) = raw.awb_statistics {
                            counters.statistics_collected += 1;
                            *last_awb = Some(stats);
                        }
                        match (
                            find_span_duration(&raw.gpu_time, "fused-pass1a-pack"),
                            find_span_duration(&raw.gpu_time, "fused-pass1b-hot"),
                            align_durs,
                            find_span_duration(&raw.gpu_time, "fused-pass2-anchor"),
                            find_span_duration(&raw.gpu_time, "fused-pass3a-temporal"),
                            find_span_duration(&raw.gpu_time, "fused-pass3b-spatial"),
                        ) {
                            (Some(p1a), Some(p1b), Some(ad), Some(p2), Some(p3a), Some(p3b)) => {
                                times
                                    .record_frame(&[p1a, p1b, ad[0], ad[1], ad[2], ad[3], ad[4], p2, p3a, p3b, visp_d]);
                            }
                            _ => times.record_unmeasured_frame(),
                        }
                    }
                    (Err(e), _, _) => {
                        failure.note(e.to_string());
                    }
                    (Ok(_), _, None) => times.record_unmeasured_frame(),
                }
            }
        }
    }

    pub(super) fn push_history_digest_parts(&self, parts: &mut Vec<DigestPart>) -> Result<(), String> {
        if let Self::Fused { denoiser, .. } = self
            && let Some(anchored) = denoiser.latest_anchored_history()
        {
            let mut values_hash = Fnv1a64::new();
            values_hash.update(
                &read_storage_image_bytes(anchored.values_dn, anchored.current_use).map_err(|e| e.to_string())?,
            );
            let mut counts_hash = Fnv1a64::new();
            counts_hash.update(
                &anchored
                    .counts
                    .read_bytes_blocking(anchored.current_use)
                    .map_err(|e| e.to_string())?,
            );
            parts.push(DigestPart {
                label: HISTORY_VALUES_PART_LABEL,
                digest: values_hash.finish(),
            });
            parts.push(DigestPart {
                label: HISTORY_COUNTS_PART_LABEL,
                digest: counts_hash.finish(),
            });
        }
        Ok(())
    }

    pub(super) fn push_memory_parts(&self, memory: &mut GpuMemoryReport) {
        match self {
            Self::FrontPass { front } => {
                memory.push("front_pass", front.plane_memory_bytes());
            }
            Self::Fused {
                denoiser,
                align_session,
                ..
            } => {
                memory.push("fused_denoise", denoiser.memory_bytes().total());
                if let Some(session) = align_session {
                    memory.push("inline_alignment", session.memory_bytes());
                }
            }
        }
    }
}
