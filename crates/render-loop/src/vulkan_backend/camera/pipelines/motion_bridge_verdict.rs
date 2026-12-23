//! Приём вердикта GPU-совмещения после fence: что с ним сделано и чем это названо в записи `answer_fate` (sim-11).
//!
//! Решения о базе и опоре принимаются здесь; каждая ветка, в том числе отбрасывающая вердикт, возвращает свой
//! [`AlignmentFate`] — молчаливых исходов нет.

use frame_journal::record::AlignmentFate;
use motion_vulkan::{InlineAlignDiagnostics, InlineAlignStatus};

use super::{GyroBase, LOG_TARGET, MotionBridge, SlotAlignMeta, recover_sensor_transform_from_gpu_fit};

impl MotionBridge {
    /// Применяет вердикт решателя слота (`None` — решатель в слоте не работал). `meta` — данные кадра, под который
    /// вердикт считали; `None` — опора с тех пор снята или заменена (замена и снятие стирают данные всех слотов),
    /// поэтому вердикт устарел.
    pub(super) fn apply_verdict(
        &mut self,
        verdict: Option<InlineAlignDiagnostics>,
        meta: Option<SlotAlignMeta>,
        stage_times_ms: &impl std::fmt::Debug,
    ) -> AlignmentFate {
        let Some(diag) = verdict else {
            return AlignmentFate::Absent;
        };
        let Some(meta) = meta.filter(|meta| meta.anchor_generation == self.anchor_generation) else {
            return AlignmentFate::Stale;
        };
        match diag.status {
            InlineAlignStatus::AppliedImageFit if meta.keyframe_generation != self.keyframe_generation => {
                AlignmentFate::StaleKeyframe
            }
            InlineAlignStatus::AppliedImageFit => self.apply_confirmed_gpu_fit(&meta, diag.frame_to_anchor),
            InlineAlignStatus::FallbackReset => {
                tracing::debug!(
                    target: LOG_TARGET,
                    stage_ms = ?stage_times_ms,
                    usable = diag.usable_tiles,
                    inliers = diag.inlier_tiles,
                    attempted = diag.attempted_tiles,
                    req = diag.required_inliers,
                    res_px = diag.residual_px,
                    err_px = diag.expected_error_px,
                    "GPU FallbackReset, перестроим опору на следующем кадре"
                );
                self.invalidate_anchor();
                self.journal.note_gpu_fallback_reset();
                AlignmentFate::AnchorReset
            }
            InlineAlignStatus::FallbackGyro => AlignmentFate::GyroOnly,
        }
    }

    /// Делает подгонку картинки подтверждённой базой гироскопа, если она восстановима и новее нынешней.
    pub(super) fn apply_confirmed_gpu_fit(
        &mut self,
        meta: &SlotAlignMeta,
        frame_to_anchor_preview: [[f64; 3]; 3],
    ) -> AlignmentFate {
        let Some(to_anchor) =
            recover_sensor_transform_from_gpu_fit(frame_to_anchor_preview, meta.anchor_origin_cells, meta.mapping)
        else {
            return AlignmentFate::Unrecoverable;
        };
        let is_newer = self
            .confirmed_base
            .as_ref()
            .is_none_or(|prev| meta.stamp.timing.exposure_start() > prev.stamp.timing.exposure_start());
        if !is_newer {
            return AlignmentFate::NotNewer;
        }
        self.confirmed_base = Some(GyroBase {
            stamp: meta.stamp.clone(),
            to_anchor,
        });
        AlignmentFate::Accepted
    }
}
