//! Маршрут кадра файла в шаге видео: прямая запись ISP в картинку кодера или прежний путь через перенос.
//!
//! Шаг видео вызывает [`CameraSession::choose_step_encoder_write`] ДО записи ISP (от решения зависит, куда пишет
//! хвост цепочки), передаёт [`StepEncoderWrite::isp_write`] в цель ISP и после записи вызывает
//! [`CameraSession::finish_step_encoder_write`]: тот либо собирает копию шага без прохода переноса, либо возвращает
//! картинку в резервы (ISP не записал кадр), либо оставляет путь с переносом шагу. Чистое решение по фактам шага —
//! в `video_path::route`, захват и возврат картинки — в `video_path::encoder_direct`.

use camera_contract::geometry::SensorOrientation;
use isp_vulkan::video::VideoPreviewScale;

use super::super::pipelines::{CameraPipelines, EncoderWrite};
use super::super::video_path::encoder::PendingEncoderFrame;
use super::super::video_path::encoder::direct::{DirectWriteClaim, DirectWriteTarget};
use super::super::video_path::encoder_feed::WritePlan;
use super::super::video_path::route::{
    DualCamMode, FileFramePlan, FullFrameNeed, RouteChoice, RouteInputs, choose_route,
};
use super::super::video_path::step_ring::StepSlot;
use super::CameraSession;
use crate::path_timing::{StepRoute, ThroughChainReason};

/// Что решено про запись кадра файла в этом шаге.
#[derive(Debug)]
pub(super) enum StepEncoderWrite {
    /// ISP пишет кадр прямо в картинку кодера (картинка взята из резервов на время шага).
    Direct(DirectWriteClaim),
    /// Прежний путь: кадр в кодер попадёт проходом переноса (если вообще попадёт); причина — в счётчик маршрутов.
    ThroughChain(ThroughChainReason),
}

impl StepEncoderWrite {
    /// Цель записи для прохода ISP.
    pub(super) fn isp_write(&self) -> EncoderWrite {
        match self {
            Self::Direct(claim) => EncoderWrite::Direct(claim.image()),
            Self::ThroughChain(_) => EncoderWrite::NotRequested,
        }
    }
}

/// Записал ли проход ISP кадр шага (иначе в файл нечего писать, а взятая картинка кодера возвращается).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IspRecording {
    Recorded,
    Failed,
}

/// Что нужно, чтобы завершить запись кадра файла после ISP.
pub(super) struct StepEncoderFinish<'a> {
    pub(super) command_buffer: ash::vk::CommandBuffer,
    pub(super) slot: StepSlot,
    pub(super) write: StepEncoderWrite,
    pub(super) isp: IspRecording,
    pub(super) frame: &'a super::video_steps::StepFrame,
    pub(super) live_plan: Option<WritePlan>,
    pub(super) now: shell_contract::clock::MonotonicNanos,
}

/// Итог записи копии шага после ISP.
pub(super) struct StepEncoderOutcome {
    /// Копии, которые вошли в сабмит шага (пусто, если кадр в файл не идёт).
    pub(super) recorded: Vec<PendingEncoderFrame>,
    /// Маршрут для счётчика (считается после принятого сабмита).
    pub(super) route: StepRoute,
}

impl CameraSession {
    /// Выбирает маршрут шага по фактам, известным до ISP, и при прямой записи захватывает картинку кодера.
    pub(super) fn choose_step_encoder_write(
        &mut self,
        pipelines: &CameraPipelines,
        slot: StepSlot,
        frame_orientation: SensorOrientation,
        live_plan: Option<&WritePlan>,
    ) -> StepEncoderWrite {
        let policy = self.video_path.switches().encoder_write;
        let dual_cam = if self.dual_cam.is_enabled() {
            DualCamMode::Enabled
        } else {
            DualCamMode::Disabled
        };
        // Полный кадр цепочки нужен читателям «прошлого полного кадра» только при половинном превью: с полным превью
        // собственная картинка пишется на каждом шаге.
        let half_preview = pipelines.video_applied_preview_scale() == Some(VideoPreviewScale::Half);
        let photo_waits = half_preview && self.video_path.photo_waits_for_full_frame();
        let Some(encoder) = self.video_path.encoder_mut() else {
            return StepEncoderWrite::ThroughChain(ThroughChainReason::NoFileFrame);
        };
        let full_frame = if photo_waits {
            FullFrameNeed::Photo
        } else if half_preview && encoder.feed().owes_front_duplicate_of_current_frame() {
            FullFrameNeed::FrontDuplicate
        } else {
            FullFrameNeed::NotNeeded
        };
        let file_extent = encoder.target_extent();
        let inputs = RouteInputs {
            file_frame: if live_plan.is_some() && !encoder.is_failed() {
                FileFramePlan::Planned
            } else {
                FileFramePlan::NotPlanned
            },
            policy,
            chain_window: pipelines.video_file_window_fit(file_extent, frame_orientation),
            dual_cam,
            full_frame,
        };
        match choose_route(&inputs) {
            RouteChoice::ThroughChain(reason) => StepEncoderWrite::ThroughChain(reason),
            RouteChoice::TryDirect => match encoder.claim_direct_write_target(slot.encoder_lane(0)) {
                DirectWriteTarget::Claimed(claim) => StepEncoderWrite::Direct(claim),
                DirectWriteTarget::Unavailable(reason) => StepEncoderWrite::ThroughChain(reason),
            },
        }
    }

    /// Завершает запись кадра файла после ISP.
    ///
    /// * `Direct`, ISP записал кадр → копия шага из уже записанной картинки (ни прохода переноса, ни `Busy`).
    /// * `Direct`, ISP не записал → картинка возвращается в резервы, кадра в файле нет.
    /// * `ThroughChain` → прежняя запись переноса, если кадр обработан и идёт в файл.
    pub(super) fn finish_step_encoder_write(
        &mut self,
        pipelines: &mut CameraPipelines,
        finish: StepEncoderFinish<'_>,
    ) -> StepEncoderOutcome {
        let StepEncoderFinish {
            command_buffer,
            slot,
            write,
            isp,
            frame,
            live_plan,
            now,
        } = finish;
        let isp_recorded = isp == IspRecording::Recorded;
        match write {
            StepEncoderWrite::Direct(claim) => {
                let Some(encoder) = self.video_path.encoder_mut() else {
                    return no_file_frame();
                };
                let Some(plan) = live_plan.filter(|_| isp_recorded) else {
                    encoder.return_unused_claim(claim);
                    return no_file_frame();
                };
                let direct = encoder.pending_direct_frame(
                    claim,
                    frame.feed,
                    plan.primary_pts_ns,
                    frame.identity.sequence,
                    frame.arrived_at,
                );
                StepEncoderOutcome {
                    recorded: vec![direct],
                    route: StepRoute::Direct,
                }
            }
            StepEncoderWrite::ThroughChain(reason) => {
                let recorded = match live_plan.filter(|_| isp_recorded) {
                    Some(plan) => self.record_step_encoder(pipelines, command_buffer, slot, frame, plan, now),
                    None => Vec::new(),
                };
                // Шаг, где ISP не записал кадр, в файл не попал по другой причине, чем решали до записи.
                let route = if isp_recorded {
                    StepRoute::ThroughChainImage(reason)
                } else {
                    StepRoute::ThroughChainImage(ThroughChainReason::NoFileFrame)
                };
                StepEncoderOutcome { recorded, route }
            }
        }
    }
}

fn no_file_frame() -> StepEncoderOutcome {
    StepEncoderOutcome {
        recorded: Vec::new(),
        route: StepRoute::ThroughChainImage(ThroughChainReason::NoFileFrame),
    }
}
