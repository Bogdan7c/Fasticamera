//! Связка `CameraSession` с контроллером измерительной пробы записи видео 06a и стабилизации 07.

use ash::vk;
use gpu_vulkan::swapchain::{
    AcquireOutcome, DisplayTarget, PresentRequest, PresentSync, SubmitProgress, SyncedPresent,
};
use isp_vulkan::video::VideoWarpGrid;
use raw_frame_stream::RawFrameLease;
use shell_contract::clock::MonotonicNanos;
use video_contract::StabilizationMode;

use super::super::continuity::Composed;
use super::super::lease::FrameChange;
use super::super::ownership::OwnershipPlan;
use super::super::pipelines::video_chain::{VideoChainSpec, VideoChainWarpMode};
use super::super::pipelines::{CameraPipelines, UiTick};
use super::super::ui_state::{UiOverlayFrame, UiOverlayState};
use super::super::video_probe::{PendingEncoderFrame, VideoProbeSinkBackend};
use super::super::video_stabilization::VideoStabilizerRuntime;
use super::record::FrameDecision;
use super::{CameraSession, Content, LOG_TARGET, Prepared, Recorded};
use crate::viewfinder::{
    ActiveWarpGridSlot, VideoProbeChainMode, VideoProbeCommandOutcome, VideoStabilizationAttachConfig,
    VideoStillRequest, VideoViewAssistMode,
};

impl CameraSession {
    /// Привязывает внешний ящик активной сетки варпа для обратной проекции тап-фокуса.
    pub(in crate::vulkan_backend) fn attach_active_warp_slot(&mut self, slot: ActiveWarpGridSlot) {
        self.video_probe.set_active_warp_slot(slot);
    }

    /// Число слотов кольца кадров, под которое настроена сессия (для дескрипторов кодера).
    pub(in crate::vulkan_backend) fn video_probe_frame_slots(&self) -> usize {
        self.frame_slots
    }

    /// Подключает готовый приёмник видеопробы к сессии камеры (и при `UnifiedVideoIsp` поднимает `VideoFastIsp`).
    pub(in crate::vulkan_backend) fn attach_video_probe_sink(
        &mut self,
        pipelines: &mut CameraPipelines,
        sink: Box<dyn VideoProbeSinkBackend>,
        chain_mode: VideoProbeChainMode,
        fps: u32,
        stab_margin_cells: (u32, u32),
        stabilization: Option<VideoStabilizationAttachConfig>,
    ) -> VideoProbeCommandOutcome {
        if self.video_probe.is_attached() {
            let _ = sink.detach();
            return VideoProbeCommandOutcome::AlreadyAttached;
        }
        let stab_enabled = stabilization.is_some_and(|cfg| cfg.mode != StabilizationMode::Off);
        let chain_spec = match chain_mode {
            VideoProbeChainMode::UnifiedVideoIsp => {
                let extent = sink.target_extent();
                let spec = VideoChainSpec {
                    target_extent: vk::Extent2D {
                        width: extent.width,
                        height: extent.height,
                    },
                    fps: if fps == 0 { 30 } else { fps },
                    stab_margin_cells: vk::Extent2D {
                        width: stab_margin_cells.0,
                        height: stab_margin_cells.1,
                    },
                    warp_mode: if stab_enabled {
                        VideoChainWarpMode::Enabled
                    } else {
                        VideoChainWarpMode::Disabled
                    },
                };
                if let Err(error) = pipelines.activate_video_chain(self.frame_slots, spec, sink.color_mode()) {
                    let _ = sink.detach();
                    return VideoProbeCommandOutcome::Rejected {
                        reason: format!("не удалось запустить видео-ISP 16b: {error}"),
                    };
                }
                Some(spec)
            }
            VideoProbeChainMode::LegacyViewfinderUpscale => None,
        };
        let stabilizer_runtime = if chain_spec.is_some()
            && let Some(cfg) = stabilization.filter(|cfg| cfg.mode != StabilizationMode::Off)
        {
            let (motion_source, motion_profile) = pipelines.motion_source_and_profile();
            let existing_gyro_ring = pipelines.denoise_gyro_ring();
            let slot = self.video_probe.active_warp_slot().clone();
            match VideoStabilizerRuntime::new(
                cfg,
                stab_margin_cells,
                motion_source,
                existing_gyro_ring,
                motion_profile,
                slot,
            ) {
                Ok(runtime) => Some(runtime),
                Err(error) => {
                    pipelines.deactivate_video_chain();
                    let _ = sink.detach();
                    return VideoProbeCommandOutcome::Rejected {
                        reason: format!("не удалось запустить стабилизатор видео: {error}"),
                    };
                }
            }
        } else {
            None
        };
        let own_ring = stabilizer_runtime
            .as_ref()
            .and_then(VideoStabilizerRuntime::own_gyro_ring);
        self.video_probe
            .install_stabilizer(stabilizer_runtime, &mut self.viewfinder);
        let outcome = self.video_probe.attach_sink(sink, chain_spec, &mut self.viewfinder);
        if outcome == VideoProbeCommandOutcome::Applied {
            if let Some(ring) = own_ring {
                pipelines.set_external_gyro_ring(Some(ring));
            }
        } else {
            self.video_probe.install_stabilizer(None, &mut self.viewfinder);
            if chain_spec.is_some() {
                pipelines.deactivate_video_chain();
            }
        }
        outcome
    }

    /// Доигрывает хвост `look-ahead` стабилизатора и отсоединяет приёмник видеопробы,
    /// предварительно гарантировав возврат всех лизингов без утечек.
    pub(in crate::vulkan_backend) fn detach_video_probe(
        &mut self,
        display: &mut DisplayTarget,
        pipelines: &mut CameraPipelines,
    ) -> VideoProbeCommandOutcome {
        let tail = self.video_probe.flush_stabilizer_tail(&mut self.viewfinder);
        for item in tail {
            self.flush_tail_frame_to_display(display, pipelines, item.lease, item.warp_grid);
        }
        pipelines.set_external_gyro_ring(None);
        let outcome = self.video_probe.detach(display, &mut self.viewfinder);
        if outcome == VideoProbeCommandOutcome::Applied {
            if display.wait_for_submitted_frames().is_ok() {
                self.tracker.note_gpu_idle();
                let released = self.ledger.release_all_after_gpu_idle();
                self.stats.leases_released_after_idle += released as u64;
                self.importer.release_all_imports_gpu_idle();
                self.waits_in_flight.clear();
            }
            pipelines.deactivate_video_chain();
        }
        outcome
    }

    fn flush_tail_frame_to_display(
        &mut self,
        display: &mut DisplayTarget,
        pipelines: &mut CameraPipelines,
        lease: RawFrameLease,
        warp_grid: Option<VideoWarpGrid>,
    ) {
        let frame = match display.acquire_frame() {
            Ok(AcquireOutcome::Ready(frame)) => frame,
            _ => {
                let _ = display.wait_for_submitted_frames();
                match display.acquire_frame() {
                    Ok(AcquireOutcome::Ready(frame)) => frame,
                    _ => {
                        self.video_probe.note_render_not_live(
                            Some(lease.passport().sensor_timestamp.as_nanos()),
                            None,
                            &mut self.viewfinder,
                        );
                        lease.release_unused();
                        return;
                    }
                }
            }
        };
        let slot = frame.ring_slot();
        let completed = self.tracker.note_slot_acquired(slot);
        self.retire_completed_work(completed);
        let mut dummy_ui = UiOverlayState::new(0);
        self.collect_slot(pipelines, slot, &mut dummy_ui);
        self.note_slot_frame_index(slot, None);

        let serial = self.tracker.next_serial();
        let physical_target = frame.pattern_target().extent;
        let logical_size = super::super::placement::logical_target_size(
            super::super::placement::PlaneSize {
                width: physical_target.width,
                height: physical_target.height,
            },
            frame.transform().quarter_turns().unwrap_or(0),
        );
        let display_logical = vk::Extent2D {
            width: logical_size.width,
            height: logical_size.height,
        };
        let now = MonotonicNanos::from_nanos(lease.passport().sensor_timestamp.as_nanos().max(0));
        self.video_probe.set_current_frame_warp(warp_grid);
        let prepared = self.prepare_isp_new(lease, serial, frame.display_color_space(), display_logical, now);

        let Prepared {
            content,
            change,
            new_lease,
            camera_wait,
            stream_inactive,
            transition,
        } = prepared;
        if stream_inactive {
            pipelines.note_stream_inactive();
            self.release_imports_when_gpu_is_done();
        }
        self.sync_and_prepare_denoise(pipelines, &content, new_lease.as_ref());

        let plan = OwnershipPlan::for_change(change, self.displayed_source.is_some());
        let mut ui = UiOverlayFrame {
            state: &mut dummy_ui,
            present_time: now,
        };
        let recorded = match self.record_content(
            pipelines,
            &frame,
            &FrameDecision {
                content: &content,
                ownership: plan,
                transition: transition.as_ref(),
                ui_tick: &UiTick::Inactive,
            },
            serial,
            &mut ui,
        ) {
            Ok(recorded) => recorded,
            Err(error) => {
                self.video_probe.set_current_frame_warp(None);
                tracing::warn!(target: LOG_TARGET, %error, "ошибка записи хвостового кадра flush");
                if let Some(lease) = new_lease {
                    lease.release_unused();
                }
                let abandoned = display.present_with_sync(frame, PresentRequest::default(), &PresentSync::none());
                if abandoned.submit == SubmitProgress::Submitted {
                    self.tracker.note_submitted(slot, serial);
                }
                return;
            }
        };
        self.video_probe.set_current_frame_warp(None);

        let processed = matches!(recorded.recorded, Recorded::IspNew { processed: true, .. });
        let committed = transition.as_ref().map(|t| {
            (
                t,
                self.commit_transition(pipelines, now, t, recorded.composed, processed),
            )
        });
        let pending_video_probe =
            self.try_record_video_probe(frame.command_buffer(), slot, pipelines, now, &content, processed);
        let wants_release_fence = self.ledger.needs_release_fence(change) && self.recovery.can_export();
        let mut sync = PresentSync::none();
        if let Some(wait) = &camera_wait {
            sync = sync.wait_for_camera_acquire(wait);
        }
        if wants_release_fence {
            sync = sync.export_release_after_submit(&self.export);
        }
        if let Some(pending) = &pending_video_probe {
            sync = sync
                .wait_extra_semaphore(
                    pending.acquired.acquire_semaphore,
                    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                )
                .signal_extra_semaphore(
                    pending.acquired.render_finished_semaphore,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                );
        }
        let SyncedPresent {
            submit,
            release_signal,
            outcome,
        } = display.present_with_sync(frame, PresentRequest::default(), &sync);
        let exported = release_signal.map(gpu_vulkan::sync::PendingReleaseSignal::export);
        match submit {
            SubmitProgress::NotSubmitted => {
                if let Some(lease) = new_lease {
                    lease.release_unused();
                }
                drop(camera_wait);
                let _ = pipelines.note_frame_not_submitted(slot);
                self.note_slot_frame(slot, None);
                self.finish_video_probe_not_submitted(pending_video_probe);
            }
            SubmitProgress::Submitted => {
                self.finish_video_probe_submitted(pending_video_probe);
                self.tracker.note_submitted(slot, serial);
                if let Some(wait) = camera_wait {
                    self.waits_in_flight.push((serial, wait));
                }
                self.note_submitted_viewfinder(slot, &content, recorded.recorded);
                pipelines.finish_denoise_submitted(slot, self.viewfinder.denoise_mut());
                if let Some((t, report)) = committed {
                    let replaced_by_held = processed && recorded.composed == Composed::Held;
                    self.note_transition_presented(now, t, report, replaced_by_held);
                }
                self.displayed_source = match (change, &content) {
                    (FrameChange::Replace, Content::Mosaic { source, .. }) => Some(*source),
                    (FrameChange::Clear | FrameChange::Consume, _) => None,
                    _ => self.displayed_source,
                };
                self.ledger.commit_submitted(change, new_lease, serial);
                if let Some(export_result) = exported {
                    self.finish_release_export(export_result, serial);
                }
                let _ = outcome;
            }
        }
    }

    /// Ставит отправку видеокадров в кодер на паузу без отсоединения swapchain.
    pub(in crate::vulkan_backend) fn pause_video_probe(&mut self) -> VideoProbeCommandOutcome {
        self.video_probe.pause(&mut self.viewfinder)
    }

    /// Снимает паузу видеозаписи, вычитая накопленный `paused_offset_ns` из меток кодера.
    pub(in crate::vulkan_backend) fn resume_video_probe(&mut self, paused_offset_ns: i64) -> VideoProbeCommandOutcome {
        self.video_probe.resume(paused_offset_ns, &mut self.viewfinder)
    }

    /// Переключает режим экранного `View Assist` (`FlatLog` ↔ `Rec709Preview`) на лету.
    pub(in crate::vulkan_backend) fn set_video_view_assist(
        &mut self,
        pipelines: &mut CameraPipelines,
        mode: VideoViewAssistMode,
    ) -> VideoProbeCommandOutcome {
        pipelines.set_video_view_assist(mode);
        self.unchanged.note_scene_changed();
        self.video_probe.set_view_assist(mode, &mut self.viewfinder)
    }

    /// Запускает съёмку фото во время видеозаписи из живого `VideoFastIsp`.
    pub(in crate::vulkan_backend) fn capture_video_still(
        &mut self,
        pipelines: &CameraPipelines,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        self.video_probe.capture_video_still(&self.context, pipelines, request)
    }

    /// Если проба активна, пишет в кодер живой кадр `VideoFastIsp` либо синтетический
    /// (размытый удержанный при переоткрытии `A2` / повтор фронтальной `30→50/60 fps` `A1`).
    pub(super) fn try_record_video_probe(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        pipelines: &CameraPipelines,
        now: MonotonicNanos,
        content: &Content,
        processed: bool,
    ) -> Option<PendingEncoderFrame> {
        let now_mono_ns = now.as_nanos();
        match content {
            Content::IspNew { identity, .. } => {
                if !processed {
                    self.video_probe.note_render_not_live(
                        Some(identity.sensor_timestamp_nanos),
                        Some(identity.sequence),
                        &mut self.viewfinder,
                    );
                    return None;
                }
                self.video_probe.note_live_identity(*identity);
                let facing = self
                    .active_stream_passport
                    .as_ref()
                    .map_or(camera_contract::ids::LensFacing::Back, |p| {
                        self.settings.crop.facing_of(&p.camera).unwrap_or_else(|| {
                            if p.camera.as_str() == "1" {
                                camera_contract::ids::LensFacing::Front
                            } else {
                                camera_contract::ids::LensFacing::Back
                            }
                        })
                    });
                let pip_layers = self
                    .video_probe
                    .is_ready()
                    .then(|| {
                        let extent = self.video_probe.sink_target_extent()?;
                        let primary_init = self.primary_encoder_initial_orientation(pipelines);
                        self.dual_cam.resolve_encoder_pip(pipelines, extent, primary_init, 0.0)
                    })
                    .flatten();
                self.video_probe.try_record_frame(
                    command_buffer,
                    slot,
                    pipelines,
                    *identity,
                    facing,
                    now_mono_ns,
                    pip_layers,
                    &mut self.viewfinder,
                )
            }
            Content::Recompose | Content::Black => {
                let primary_init = self.primary_encoder_initial_orientation(pipelines);
                let dual_cam = self.dual_cam.is_enabled().then_some((&self.dual_cam, primary_init));
                self.video_probe.try_record_repeat_frame(
                    command_buffer,
                    slot,
                    pipelines,
                    now_mono_ns,
                    dual_cam,
                    &mut self.viewfinder,
                )
            }
            Content::Mosaic { .. } => None,
        }
    }

    /// Учитывает срыв сабмита до очереди для ожидающей записи кодера.
    pub(super) fn finish_video_probe_not_submitted(&mut self, pending: Option<PendingEncoderFrame>) {
        if let Some(pending) = pending {
            self.video_probe.on_submit_not_submitted(pending, &mut self.viewfinder);
        }
    }

    /// Отправляет записанный кадр кодера в `vkQueuePresentKHR` с `SENSOR_TIMESTAMP` после успешного сабмита.
    pub(super) fn finish_video_probe_submitted(&mut self, pending: Option<PendingEncoderFrame>) {
        if let Some(pending) = pending
            && self.video_probe.on_submit_succeeded(pending, &mut self.viewfinder)
        {
            self.dual_cam.note_encoder_pip_composed();
        }
    }
}
