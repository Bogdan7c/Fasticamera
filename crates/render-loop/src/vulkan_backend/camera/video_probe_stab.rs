//! Методы управления стабилизатором и очередью `look-ahead` на [`VideoProbeController`].
//!
//! Вынесены в отдельный модуль для соблюдения лимита размера `video_probe.rs`.

use std::sync::Arc;

use isp_vulkan::video::VideoWarpGrid;
use raw_frame_stream::RawFrameLease;
use shell_contract::motion::MotionRing;

use crate::viewfinder::ActiveWarpGridSlot;

use super::video_probe::VideoProbeController;
use super::video_stabilization::{
    FlushedStabilizerFrame, StabilizeIngest, StabilizerDiagnosticsSnapshot, StabilizerFrameMeta, VideoStabilizerRuntime,
};
use super::viewfinder_stats::ViewfinderStats;

impl VideoProbeController {
    pub(super) fn set_active_warp_slot(&mut self, slot: ActiveWarpGridSlot) {
        self.active_warp_slot = slot;
    }

    pub(super) fn active_warp_slot(&self) -> &ActiveWarpGridSlot {
        &self.active_warp_slot
    }

    pub(super) fn is_stabilizer_active(&self) -> bool {
        self.stabilizer.is_some()
    }

    pub(super) fn install_stabilizer(
        &mut self,
        stabilizer: Option<VideoStabilizerRuntime>,
        stats: &mut ViewfinderStats,
    ) {
        self.current_frame_warp = None;
        self.stabilizer = stabilizer;
        let snap = self.stabilizer.as_ref().map_or_else(
            StabilizerDiagnosticsSnapshot::default,
            VideoStabilizerRuntime::diagnostics,
        );
        stats.video_probe_mut().note_stabilizer(snap);
    }

    pub(super) fn ingest_for_stabilization(
        &mut self,
        lease: RawFrameLease,
        meta: &StabilizerFrameMeta,
        stats: &mut ViewfinderStats,
    ) -> StabilizeIngest<RawFrameLease> {
        let Some(stab) = self.stabilizer.as_mut() else {
            return StabilizeIngest::Ready { lease, warp_grid: None };
        };
        let out = stab.ingest_frame(lease, meta, None);
        stats.video_probe_mut().note_stabilizer(stab.diagnostics());
        out
    }

    pub(super) fn set_current_frame_warp(&mut self, grid: Option<VideoWarpGrid>) {
        self.current_frame_warp = grid;
    }

    pub(super) fn current_frame_warp(&self) -> Option<&VideoWarpGrid> {
        self.current_frame_warp.as_ref()
    }

    pub(super) fn sync_stabilizer_gyro_ring(&mut self, ring: Option<Arc<MotionRing>>) {
        if let Some(stab) = self.stabilizer.as_mut() {
            stab.sync_gyro_ring(ring);
        }
    }

    pub(super) fn flush_stabilizer_tail(
        &mut self,
        stats: &mut ViewfinderStats,
    ) -> Vec<FlushedStabilizerFrame<RawFrameLease>> {
        self.current_frame_warp = None;
        let Some(mut stab) = self.stabilizer.take() else {
            return Vec::new();
        };
        let flushed = stab.flush_tail();
        stats.video_probe_mut().note_stabilizer(stab.diagnostics());
        flushed
    }

    pub(super) fn abort_stabilizer_queue(&mut self, stats: &mut ViewfinderStats) {
        self.current_frame_warp = None;
        if let Some(stab) = self.stabilizer.as_mut() {
            let _ = stab.abort_and_release();
            stats.video_probe_mut().note_stabilizer(stab.diagnostics());
        }
    }
}
