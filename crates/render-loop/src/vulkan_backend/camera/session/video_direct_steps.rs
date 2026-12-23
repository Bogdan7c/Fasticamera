//! Маршрут кадра файла в шаге видео: прямая запись ISP в картинку кодера или прежний путь через перенос.
//!
//! Шаг видео вызывает [`CameraSession::choose_step_encoder_write`] ДО записи ISP (от решения зависит, куда пишет
//! хвост цепочки), передаёт [`StepEncoderWrite::isp_write`] в цель ISP и после записи вызывает
//! [`CameraSession::finish_step_encoder_write`]: тот либо собирает копию шага без прохода переноса, либо возвращает
//! картинку в резервы (ISP не записал кадр), либо оставляет путь с переносом шагу. Чистое решение по фактам шага —
//! в `video_path::route`, захват и возврат картинки — в `video_path::encoder_direct`.

use camera_contract::geometry::SensorOrientation;
use isp_vulkan::video::VideoPreviewScale;

use super::super::dual_cam::encoder_card::EncoderBaseLayer;
use super::super::dual_cam::encoder_front_for_rear;
use super::super::pipelines::{CameraPipelines, EncoderWrite};
use super::super::video_path::encoder::PendingEncoderFrame;
use super::super::video_path::encoder::direct::{
    CardOverFailed, CardOverFrame, CardOverlay, DirectWriteClaim, DirectWriteTarget,
};
use super::super::video_path::encoder_feed::{DuplicateSettlement, WritePlan};
use super::super::video_path::route::{
    DirectPlan, DualCamMode, FileFramePlan, FullFrameNeed, RouteChoice, RouteInputs, choose_route,
};
use super::super::video_path::step_ring::StepSlot;
use super::CameraSession;
use crate::path_timing::{StepRoute, ThroughChainReason};
use isp_vulkan::video::DirectEncoderWrite;

/// Картинки кодера, взятые под прямую запись шага, и как в них ложится кадр.
#[derive(Debug)]
pub(super) struct DirectStepWrite {
    /// Основная картинка (метка живого кадра).
    primary: DirectWriteClaim,
    /// Картинка дубля кадра фронтальной камеры (файл 50/60): те же пиксели, метка `pts + период файла`. `None` —
    /// дубль не обещан или второй картинки нет (тогда он считается как «кодер занят»).
    duplicate: Option<DirectWriteClaim>,
    /// Окно кадра цепочки в картинке кодера и заказ полной картинки.
    plan: DirectPlan,
}

/// Что решено про запись кадра файла в этом шаге.
#[derive(Debug)]
pub(super) enum StepEncoderWrite {
    /// ISP пишет кадр прямо в картинку кодера (картинка взята из резервов на время шага).
    Direct(DirectStepWrite),
    /// Прежний путь: кадр в кодер попадёт проходом переноса (если вообще попадёт); причина — в счётчик маршрутов.
    ThroughChain(ThroughChainReason),
}

impl StepEncoderWrite {
    /// Цель записи для прохода ISP.
    pub(super) fn isp_write(&self) -> EncoderWrite {
        match self {
            Self::Direct(write) => EncoderWrite::Direct(DirectEncoderWrite {
                image: write.primary.image(),
                placement: write.plan.placement,
                duplicate: write.duplicate.as_ref().map(DirectWriteClaim::image),
                full_picture: write.plan.full_picture,
            }),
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
        rear_ts_ns: i64,
        live_plan: Option<&WritePlan>,
    ) -> StepEncoderWrite {
        let policy = self.video_path.switches().encoder_write;
        // Метка следующего живого кадра в очереди (кадр остаётся в очереди): по ней решается судьба дубля.
        // При стабилизации следующий кадр на выход уже взят из очереди видоискателя и лежит в окне look-ahead: спрашиваем
        // сначала окно, потом очередь.
        let next_live_sensor_ts_ns = self
            .video_path
            .next_stabilized_output_timestamp_ns()
            .or_else(|| self.frames.next_queued_sensor_timestamp_ns());
        let dual_cam = match self.dual_cam.encoder_base_layer() {
            EncoderBaseLayer::NoSecondLayer => DualCamMode::Disabled,
            EncoderBaseLayer::RearCamera => DualCamMode::RearIsBaseLayer,
            EncoderBaseLayer::FrontCamera => DualCamMode::FrontIsBaseLayer,
        };
        // Метку этого кадра задней заняли кадры фронталки: в файл он не пойдёт, и писать его в картинку кодера нельзя
        // (картинку, в которую записал ISP, потом не вернуть). Пара решится после ISP, но ответ известен уже сейчас.
        if self.dual_cam.rear_output_is_superseded(rear_ts_ns) {
            return StepEncoderWrite::ThroughChain(ThroughChainReason::NoFileFrame);
        }
        // Полный кадр цепочки нужен читателям «прошлого полного кадра» только при половинном превью: с полным превью
        // собственная картинка пишется на каждом шаге.
        let half_preview = pipelines.video_applied_preview_scale() == Some(VideoPreviewScale::Half);
        let photo_waits = half_preview && self.video_path.photo_waits_for_full_frame();
        let Some(encoder) = self.video_path.encoder_mut() else {
            return StepEncoderWrite::ThroughChain(ThroughChainReason::NoFileFrame);
        };
        let full_frame = if photo_waits {
            FullFrameNeed::Photo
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
            RouteChoice::TryDirect(plan) => match encoder.claim_direct_write_target(slot.encoder_lane(0)) {
                DirectWriteTarget::Claimed(primary) => {
                    // Дубль кадра фронталки (файл 50/60) пишется тем же проходом во вторую картинку кодера.
                    // Дубль не должен стоить живого кадра: следующий кадр уже в очереди раньше слота дубля — слот ему.
                    let duplicate_settlement = encoder.feed_mut().settle_planned_duplicate(next_live_sensor_ts_ns);
                    let duplicate = if duplicate_settlement == DuplicateSettlement::Kept {
                        encoder.claim_duplicate_write_target(slot.encoder_lane(1))
                    } else {
                        None
                    };
                    StepEncoderWrite::Direct(DirectStepWrite {
                        primary,
                        duplicate,
                        plan,
                    })
                }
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
        let primary_initial = self.primary_encoder_initial_orientation(pipelines);
        match write {
            StepEncoderWrite::Direct(write) => {
                let Some(encoder) = self.video_path.encoder_mut() else {
                    return no_file_frame();
                };
                let Some(plan) = live_plan.filter(|_| isp_recorded) else {
                    encoder.return_unused_claim(write.primary);
                    if let Some(duplicate) = write.duplicate {
                        encoder.return_unused_claim(duplicate);
                    }
                    return no_file_frame();
                };
                // `Dual-Cam`: карточка фронталки поверх кадра задней, уже записанного ISP в эту же картинку.
                let overlay = match (self.dual_cam.encoder_base_layer(), encoder_front_for_rear(frame.front)) {
                    (EncoderBaseLayer::RearCamera, Some(front)) => {
                        match self
                            .dual_cam
                            .resolve_encoder_card(encoder.target_extent(), primary_initial, front)
                        {
                            Some((pip, card)) => match encoder.record_card_over_direct_write(
                                command_buffer,
                                &write.primary,
                                pip,
                                card,
                                CardOverFrame {
                                    pts_ns: plan.primary_pts_ns,
                                    sequence: frame.identity.sequence,
                                    sensor_ns: frame.identity.sensor_timestamp_nanos,
                                },
                                &mut self.viewfinder,
                            ) {
                                Ok(()) => CardOverlay::Drawn,
                                // Кодер помечен сбойным: кадр без карточки не покажется (показ отброшен). Копия всё
                                // равно идёт в сабмит: ISP уже записал в картинку, и сабмит обязан дождаться её
                                // семафора acquire.
                                Err(CardOverFailed) => CardOverlay::NotDrawn,
                            },
                            None => CardOverlay::NotDrawn,
                        }
                    }
                    _ => CardOverlay::NotDrawn,
                };
                let mut recorded = vec![encoder.pending_direct_frame(
                    write.primary,
                    frame.feed,
                    plan.primary_pts_ns,
                    frame.identity.sequence,
                    frame.arrived_at,
                    overlay,
                )];
                recorded.extend(encoder.pending_direct_duplicate(write.duplicate, &mut self.viewfinder));
                StepEncoderOutcome {
                    recorded,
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
