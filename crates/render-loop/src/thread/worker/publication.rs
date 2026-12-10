//! Публикация статуса потока рендера: пересчёт производных полей и копия под коротким замком.
//!
//! Вынесено из `worker.rs` без изменения поведения (предел размера модуля): это один связный узел «статус наружу».

use std::sync::PoisonError;

use super::RenderWorker;
use crate::backend::DisplayBackend;
use crate::surface_state::SurfacePhase;
use crate::thread::frame_clock::FrameClock;
use crate::thread::status::RenderState;
use crate::viewfinder::HorizonReport;

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    pub(super) fn publish(&mut self) {
        self.refresh_derived_status(false);
        self.store_status();
    }

    pub(super) fn publish_final(&mut self) {
        self.refresh_derived_status(true);
        self.store_status();
    }

    fn refresh_derived_status(&mut self, stopped: bool) {
        self.status.state = if stopped {
            RenderState::Stopped
        } else if self.status.fault.is_some() {
            RenderState::Faulted
        } else {
            match self.machine.phase() {
                SurfacePhase::NoSurface => RenderState::WaitingForSurface,
                SurfacePhase::AwaitingSize { .. } => RenderState::AwaitingSize,
                SurfacePhase::Attached { .. } if self.machine.is_paused() => RenderState::Paused,
                SurfacePhase::Attached { .. } => RenderState::Presenting,
                SurfacePhase::Unusable { .. } => RenderState::SurfaceUnusable,
                SurfacePhase::Faulted => RenderState::Faulted,
            }
        };
        self.status.generation = self.machine.current_generation();
        // Номер окна и число итераций — свежие на каждой итерации; сводка круга потока — не реже интервала опроса
        // диагностики (она не зависит от кадров показа: без показа опроса бэкенда нет, а поток всё равно работает).
        self.status.video_path_timing.window = self.loop_timing.window();
        if self
            .loop_timing
            .take_refresh_due(self.config.diagnostics_poll_interval())
        {
            self.status.video_path_timing.loop_cpu = self.loop_timing.snapshot();
        }
        self.status.stale_changes = self.machine.stale_changes();
    }

    pub(super) fn store_status(&self) {
        // Доска берёт факты из ТОГО ЖЕ статуса, который сейчас сохраняется: экран видит их согласованно со статусом
        // (путь снят, сессия показа ушла или бэкенд неисправен — «фактов нет» уходит на доску вместе со статусом).
        let probe = self
            .status
            .backend
            .viewfinder
            .as_ref()
            .map(|viewfinder| &viewfinder.video_probe);
        self.horizon_board.publish(HorizonReport::from_probe(probe));
        let mut shared = self.shared_status.lock().unwrap_or_else(PoisonError::into_inner);
        *shared = self.status.clone();
    }
}
