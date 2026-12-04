//! Работы стенда насыщения и сверка паритета на устройстве для GPU-совмещения (`motion-vulkan`, сессия 05b).

use camera_contract::geometry::PixelSize;
use isp_vulkan::saturation::GpuMemoryReport;
use motion_vulkan::AlignmentSchedule;
use motion_vulkan::saturation::{
    MotionAlignBenchConfig, MotionAlignBenchMode, MotionAlignSaturation, VIDEO_FRAME_SIZE, VIEWFINDER_FRAME_SIZE,
    run_motion_device_parity,
};

use super::*;
use crate::saturation_bench::catalog::{MotionAlignResolution, MotionAlignVariant};
use crate::saturation_bench::stage_parity::{MemoryMismatches, ParityCoverage, StageParityOutcome, StageParityRecord};

struct MotionAlignWork(MotionAlignSaturation);

impl BenchWork for MotionAlignWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut self.0
    }
    fn slots(&self) -> usize {
        self.0.slots()
    }
    fn pass_times(&self) -> PassTimeSummary {
        self.0.pass_times()
    }
    fn take_failure(&mut self) -> Option<String> {
        self.0.take_failure()
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.0.output_digest().map_err(|error| error.to_string())
    }
    fn extras(&self) -> WorkloadExtras {
        let mem = self.0.gpu_memory();
        let mut report = GpuMemoryReport::default();
        report.push("motion_pyramids", mem.pyramids_bytes);
        report.push("motion_scratch", mem.scratch_bytes);
        report.push("motion_input", mem.input_bytes);
        WorkloadExtras {
            gpu_memory: Some(report),
            ..WorkloadExtras::default()
        }
    }
}

fn frame_size_for(resolution: MotionAlignResolution) -> PixelSize {
    match resolution {
        MotionAlignResolution::Viewfinder4096x3072 => VIEWFINDER_FRAME_SIZE,
        MotionAlignResolution::Video4096x2304 => VIDEO_FRAME_SIZE,
    }
}

fn parity_frame_size_for(resolution: MotionAlignResolution) -> PixelSize {
    let host = frame_size_for(resolution);
    let side = |v: u32| (v / 4 / 4 * 4).max(4);
    PixelSize::new(side(host.width), side(host.height))
}

impl GpuWorkloadExecutor {
    pub(super) fn build_motion_align(
        &self,
        resolution: MotionAlignResolution,
        variant: MotionAlignVariant,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let mode = match variant {
            MotionAlignVariant::CoarseThenFine => MotionAlignBenchMode::CoarseThenFine,
            MotionAlignVariant::FullTwoStage => MotionAlignBenchMode::FullTwoStage,
            MotionAlignVariant::ScreenPreviewFast => MotionAlignBenchMode::ScreenPreviewFast,
            MotionAlignVariant::PyramidOnly => MotionAlignBenchMode::PyramidOnly,
        };
        let work = MotionAlignSaturation::new(
            &self.context,
            MotionAlignBenchConfig {
                frame_size: frame_size_for(resolution),
                mode,
                frame_slots: self.slots(),
            },
        )
        .map_err(|error| BuildError(WorkloadFailure::new(FailureKind::BuildFailed, error.to_string())))?;
        Ok(Box::new(MotionAlignWork(work)))
    }

    /// Паритет GPU-совмещения против CPU-эталона `camera-motion` прямо на устройстве (для `stage_parity`).
    pub(super) fn motion_stage_parity(
        &self,
        resolution: MotionAlignResolution,
        variant: MotionAlignVariant,
    ) -> Option<StageParityOutcome> {
        let schedule = match variant {
            MotionAlignVariant::CoarseThenFine => AlignmentSchedule::CoarseThenFine,
            MotionAlignVariant::FullTwoStage => AlignmentSchedule::FullTwoStage,
            MotionAlignVariant::ScreenPreviewFast => AlignmentSchedule::SingleStageFromSeed,
            MotionAlignVariant::PyramidOnly => return None,
        };
        let frame_size = parity_frame_size_for(resolution);
        let outcome = match run_motion_device_parity(&self.context, frame_size, schedule) {
            Ok(rec) => StageParityOutcome::Measured(StageParityRecord {
                tolerance: "corner_diff <= 0.08 px + flat_refusal",
                width: rec.width,
                height: rec.height,
                frames: rec.frames,
                folded_frames: rec.aligned_frames,
                folds_required: 4,
                max_abs: rec.max_corner_diff_px as f32,
                over_tolerance: rec.over_tolerance,
                nan_samples: rec.nan_count,
                decision_mismatches: rec.refusal_mismatches,
                memory: MemoryMismatches::default(),
                first_violation: rec.first_violation,
                coverage: ParityCoverage::default(),
            }),
            Err(error) => StageParityOutcome::Unavailable {
                reason: error.to_string(),
            },
        };
        Some(outcome)
    }
}
