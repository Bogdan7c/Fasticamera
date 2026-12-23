//! Исход кадра шумодава: учёт отправленного кадра, откат неотправленного и сбор слота после fence.
//!
//! Вынесено из `viewfinder_denoise.rs` (предел размера модуля). Здесь же снимается итог отправленного кадра для
//! журнала [`SubmittedDenoise`]: он собирается в момент, когда кадр уже принят очередью (E35), поэтому откат
//! отправки записи журнала не оставляет.

use denoise_model::{FusedSpatialMode, RestartReason, ViewfinderPolicyState};
use denoise_vulkan::FusedOutcome;
use frame_journal::record::AlignmentFate;
use isp_vulkan::viewfinder::{FrontPassSlotReport, ViewfinderError};

use super::ViewfinderDenoisePass;
use super::errors::map_quality_error;
use super::journal_facts::{BypassedDenoiseFrame, DenoiseFactsWish, SubmittedDenoise, SubmittedDenoiseFrame};
use super::slots::{DenoiserSet, PendingSlotCommit};
use crate::vulkan_backend::camera::pipelines::motion_bridge::AlignOutcome;
use crate::vulkan_backend::camera::viewfinder_stats::DenoiseStats;

impl ViewfinderDenoisePass {
    /// Фиксирует успешный сабмит кадра: обновляет статистику, политику и базу шагового совмещения. Возвращает итог
    /// кадра для журнала (`None`, если журнал факты не просит или шумодав кадра не касался).
    pub(in crate::vulkan_backend::camera) fn finish_submitted(
        &mut self,
        slot: usize,
        stats: &mut DenoiseStats,
        wish: DenoiseFactsWish,
    ) -> Option<SubmittedDenoise> {
        let bypass_state = self.pending_bypass_slots.get_mut(slot).and_then(Option::take);
        match bypass_state {
            Some(ViewfinderPolicyState::DaylightBypass) => stats.note_daylight_bypass_frame(),
            Some(ViewfinderPolicyState::BurstBypass) => stats.note_burst_bypass_frame(),
            Some(ViewfinderPolicyState::Active | ViewfinderPolicyState::ManualOff) | None => {}
        }
        stats.note_policy_telemetry(self.policy.telemetry(self.live.is_some()));
        let Some(commit) = self.pending_slots.get_mut(slot).and_then(Option::take) else {
            stats.note_memory_bytes(self.denoise_memory_bytes(), self.alignment_memory_bytes());
            return bypass_state
                .filter(|_| wish == DenoiseFactsWish::Wanted)
                .map(|state| SubmittedDenoise::Bypassed(self.bypassed_frame_facts(state)));
        };
        let restarted = matches!(commit.in_flight.outcome, FusedOutcome::Restarted { .. });
        match &commit.in_flight.outcome {
            FusedOutcome::Folded { .. } => stats.note_folded(),
            FusedOutcome::Restarted { reason, .. } => {
                stats.note_restarted(reason);
                if let Some(explicit) = commit.in_flight.explicit_reset
                    && matches!(reason, RestartReason::FirstFrame)
                {
                    // Если набор пересоздан (например после SurfaceLost/Off/Reenabled), сохраняем реальную причину в отчёте.
                    stats.note_explicit_reset(explicit);
                }
            }
            FusedOutcome::NoFrameYet | FusedOutcome::Refused(_) | FusedOutcome::Failed => {}
        }
        if commit.memory_carried_to_new_grid {
            stats.note_grid_carried();
        }
        // Итог для журнала снимается до того, как мост движения заберёт из заявки штампы кадра.
        let facts =
            (wish == DenoiseFactsWish::Wanted).then(|| SubmittedDenoise::Frame(self.submitted_frame_facts(&commit)));
        // Перенос памяти в новую сетку делает кадр смены новым якорем так же, как перезапуск: прежний якорь движения
        // лежал в старой сетке.
        let anchor_replaced = restarted || commit.memory_carried_to_new_grid;
        self.motion_bridge.commit_after_submit(
            anchor_replaced,
            commit.recorded_anchor,
            commit.promoted_keyframe,
            commit.target_stamp,
            commit.sensor_to_anchor,
        );
        stats.note_memory_bytes(self.denoise_memory_bytes(), self.alignment_memory_bytes());
        facts
    }

    /// Итог кадра, обработанного шумодавом.
    fn submitted_frame_facts(&self, commit: &PendingSlotCommit) -> SubmittedDenoiseFrame {
        let recorded = commit.journal;
        let preset = self.presets.preset(recorded.strength);
        let live = self.live.as_ref().map(|set| &set.denoiser);
        SubmittedDenoiseFrame {
            outcome: commit.in_flight.outcome.clone(),
            explicit_reset: commit.in_flight.explicit_reset,
            grid_carry: commit.memory_carried_to_new_grid,
            keyframe_promoted: commit.promoted_keyframe,
            recorded,
            frames_held: live.map_or(0, denoise_vulkan::FusedDenoiser::frames_held),
            history_limit: live.map_or(preset.temporal_params.limit.frames(), |denoiser| {
                denoiser.accumulation_limit_frames()
            }),
            carried_frames: recorded.carried_frames,
            temporal_knobs: preset.temporal_knobs,
            spatial_params: (recorded.layers.spatial != FusedSpatialMode::Off).then_some(preset.spatial_params),
        }
    }

    /// Итог кадра, обошедшего шумодав.
    fn bypassed_frame_facts(&self, state: ViewfinderPolicyState) -> BypassedDenoiseFrame {
        let preset = self.presets.preset(self.strength);
        BypassedDenoiseFrame {
            policy_state: state,
            context: self.policy.context(),
            strength: self.strength,
            history_limit: preset.temporal_params.limit.frames(),
            temporal_knobs: preset.temporal_knobs,
        }
    }

    /// Командный буфер не ушёл на GPU: откатывает учёт шумодава и встроенного GPU-совмещения.
    pub(in crate::vulkan_backend::camera) fn note_frame_not_submitted(&mut self, slot: usize) {
        if let Some(entry) = self.pending_bypass_slots.get_mut(slot) {
            *entry = None;
        }
        if let Some(prepared) = self.prepared.take()
            && let Some(cause) = prepared.explicit_reset
        {
            self.pending_reset.get_or_insert(cause);
        }
        if let Some(entry) = self.pending_slots.get_mut(slot)
            && let Some(commit) = entry.take()
        {
            if let Some(cause) = commit.in_flight.explicit_reset {
                self.pending_reset.get_or_insert(cause);
            }
            // Пересозданный шумодав остаётся пересозданным и для следующего кадра: причина достаётся ему.
            self.journal.rearm_created(commit.journal.recreation);
        }
        self.motion_bridge.note_frame_not_submitted(slot);
        if let Some(live) = self.live.as_mut() {
            live.denoiser.note_frame_not_submitted();
            if let Some(in_use) = live.slots_in_use.get_mut(slot) {
                *in_use = false;
            }
        }
    }

    /// Собирает статистику AWB и тайминги слота после fence, освобождая уходящие наборы.
    pub(in crate::vulkan_backend::camera) fn collect_slot(
        &mut self,
        slot: usize,
        stats: &mut DenoiseStats,
    ) -> Result<Option<FrontPassSlotReport>, ViewfinderError> {
        let mut first_error: Option<ViewfinderError> = None;

        for set in &mut self.retiring {
            if set.slots_in_use.get(slot).copied().unwrap_or(false) {
                set.slots_in_use[slot] = false;
                if let Err(err) = set.denoiser.collect_raw_slot(slot)
                    && first_error.is_none()
                {
                    first_error = Some(map_quality_error(err));
                }
            }
        }
        self.retiring.retain(DenoiserSet::is_in_flight);

        let mut live_report = None;
        if let Some(live) = self.live.as_mut()
            && live.slots_in_use.get(slot).copied().unwrap_or(false)
        {
            live.slots_in_use[slot] = false;
            match live.denoiser.collect_raw_slot(slot) {
                Ok(report) => {
                    stats.note_gpu_time(&report.gpu_time);
                    live_report = Some(FrontPassSlotReport {
                        front_gpu_time: report.gpu_time,
                        awb_statistics: report.awb_statistics,
                    });
                }
                Err(err) => {
                    if first_error.is_none() {
                        first_error = Some(map_quality_error(err));
                    }
                }
            }
        }

        self.motion_bridge.collect_slot(slot, stats);
        stats.note_memory_bytes(self.denoise_memory_bytes(), self.alignment_memory_bytes());
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(live_report)
    }

    /// Журнал: итог GPU-решателя слота (вердикт и плитки), собранного последним `collect_slot` (отдаётся один раз;
    /// `None` — решатель в слоте не работал).
    pub(in crate::vulkan_backend::camera) fn take_align_outcome(&mut self, slot: usize) -> Option<AlignOutcome> {
        self.motion_bridge.take_align_outcome(slot)
    }

    /// Журнал: что мост сделал с вердиктом слота (отдаётся один раз).
    pub(in crate::vulkan_backend::camera) fn take_align_fate(&mut self, slot: usize) -> AlignmentFate {
        self.motion_bridge.take_align_fate(slot)
    }
}
