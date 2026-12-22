//! Заполнитель переворота `back <-> front` в записи (решение владельца Q1 = B): размытый последний выход цепочки
//! на сетке файла, пока новая камера ещё не дала кадров.

use gpu_vulkan::sync::QueueSubmission;
use shell_contract::clock::MonotonicNanos;

use super::super::pipelines::CameraPipelines;
use super::super::video_path::encoder::EncoderSource;
use super::super::video_path::encoder_feed::EncoderCopy;
use super::super::video_path::state::ArmedPath;
use super::super::video_path::step_ring::StepSlot;
use super::video_steps::SYNC_STAGE;
use super::{CameraSession, LOG_TARGET};

impl CameraSession {
    /// Заполнитель переворота в записи: размытый последний выход цепочки на сетке файла, пока камеры нет.
    pub(super) fn run_transition_filler(&mut self, pipelines: &CameraPipelines, now: MonotonicNanos) {
        // `Dual-Cam` на простое задней: кадры файла даёт сама фронталка (её шаги), заполнитель молчит.
        // Окно заполнителя живёт, пока в файл не записан первый живой кадр новой камеры (а не пока поток «ушёл»):
        // при look-ahead кадр уже пришёл, но выхода ещё нет.
        if !(self.video_path.is_stream_inactive() || self.video_path.is_filler_window_open())
            || self.dual_cam.front_leads()
        {
            return;
        }
        let primary_initial = self.primary_encoder_initial_orientation(pipelines);
        loop {
            let Some(encoder) = self.video_path.encoder_mut() else {
                return;
            };
            if encoder.is_failed() {
                return;
            }
            let due = encoder.feed().due_filler(now.as_nanos());
            let Some(first) = due.first().copied() else {
                return;
            };
            let extent = encoder.target_extent();
            let Some(source) = self.filler_encoder_source(pipelines, extent, primary_initial, first.blur_radius_px)
            else {
                return;
            };
            let slot = match self.video_path.armed().map(|armed| armed.try_next_step_slot()) {
                Some(Ok(Some(slot))) => slot,
                _ => return,
            };
            if !self.submit_filler_step(slot, &source, &due, now) {
                return;
            }
        }
    }

    /// Картинка размытого заполнителя: последний выход цепочки (с карточкой фронталки при `Dual-Cam`) с радиусом
    /// размытия `blur_radius_px`. `None` — картинки нет.
    pub(super) fn filler_encoder_source(
        &self,
        pipelines: &CameraPipelines,
        extent: ash::vk::Extent2D,
        primary_initial: camera_contract::geometry::SensorOrientation,
        blur_radius_px: f32,
    ) -> Option<EncoderSource> {
        // Основа заполнителя — последний ПОКАЗАННЫЙ кадр: хранимая копия, если экран уже прячет кадры (выход цепочки
        // тогда перезаписан скрытым), иначе живой выход цепочки.
        let primary = self
            .video_path
            .armed()
            .and_then(|armed| armed.shown_frame.source())
            .or_else(|| pipelines.live_shown_frame_source())?;
        match self.dual_cam.resolve_encoder_pip(
            primary,
            extent,
            primary_initial,
            blur_radius_px,
            self.dual_cam.held_encoder_front(),
        ) {
            Some((base, pip, card)) => Some(EncoderSource::Pip { base, pip, card }),
            None => {
                let (source, window) = primary;
                Some(EncoderSource::Single {
                    source,
                    window: window.crop_to_aspect_fill(extent.width, extent.height),
                    view: gpu_vulkan::compositor::CompositeViewOptions {
                        blur_radius_px,
                        ..gpu_vulkan::compositor::CompositeViewOptions::PASSTHROUGH
                    },
                })
            }
        }
    }

    /// Один сабмит заполнителя: до двух кадров (по полосам шага). `false` — дальше не пытаться в этом пробуждении.
    pub(super) fn submit_filler_step(
        &mut self,
        slot: StepSlot,
        source: &EncoderSource,
        due: &[super::super::video_path::transition_filler::FillerSlot],
        now: MonotonicNanos,
    ) -> bool {
        self.collect_step_slot_if_due_without_pipelines(slot);
        let Some(armed) = self.video_path.armed_mut() else {
            return false;
        };
        let command_buffer = match armed.steps.begin(slot) {
            Ok(command_buffer) => command_buffer,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "запись шага заполнителя не начата");
                return false;
            }
        };
        let Some(encoder) = armed.encoder.as_mut() else {
            armed.steps.abandon(slot);
            return false;
        };
        let mut pending = Vec::new();
        for (lane_copy, filler) in due
            .iter()
            .take(super::super::video_path::step_ring::ENCODER_LANES_PER_STEP)
            .enumerate()
        {
            if let Some(recorded) = encoder.record_copy(
                command_buffer,
                slot.encoder_lane(lane_copy),
                source,
                EncoderCopy::TransitionFiller,
                None,
                filler.pts_ns,
                None,
                now.as_nanos(),
                &mut self.viewfinder,
            ) {
                pending.push(recorded);
            }
        }
        if pending.is_empty() {
            armed.steps.abandon(slot);
            return false;
        }
        #[cfg(not(target_os = "android"))]
        encoder.record_frame_sum_copies(command_buffer, &pending);
        let mut submission = QueueSubmission::new();
        for frame in &pending {
            submission = submission
                .wait_binary_handle(frame.acquired.acquire_semaphore, frame.acquire_wait_stage)
                .signal_binary_handle(frame.acquired.render_finished_semaphore, SYNC_STAGE);
        }
        let serial = self.tracker.next_serial();
        let ArmedPath { steps, encoder, .. } = armed;
        match steps.submit(slot, submission, &self.gpu_done) {
            Ok(_) => {
                self.tracker.note_submitted(slot.resource_slot, serial);
                if let Some(encoder) = encoder.as_mut() {
                    let report = encoder.present_submitted(slot, pending, now.as_nanos(), &mut self.viewfinder);
                    for _ in 0..report.pip_presented {
                        self.dual_cam.note_encoder_pip_composed();
                    }
                }
                true
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "сабмит заполнителя не принят");
                self.viewfinder.video_probe_mut().note_step_submit_failure();
                if let Some(encoder) = encoder.as_mut() {
                    encoder.on_step_not_submitted(pending, &mut self.viewfinder);
                }
                false
            }
        }
    }
}
