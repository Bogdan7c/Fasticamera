//! Завершение сабмита, учёт показанных кадров и освобождение release-fence (вынесено из `session.rs`).

use frame_journal::record::FrameKey;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::SubmissionSerial;
use gpu_vulkan::swapchain::{PresentOutcome as GpuPresentOutcome, SwapchainError};
use gpu_vulkan::sync::{ExportableSemaphore, GpuReleaseFence};
use raw_frame_stream::RawFrameLease;

use super::super::export_recovery::RecoveryStep;
use super::super::lease::FrameChange;
use super::super::pipelines::IspPresentation;
use super::answer_ledger::AnswerSource;
use super::slot::SlotFrame;
use super::{CameraSession, Content, LOG_TARGET, Recorded};
use crate::camera_diagnostics::PresentedCameraFrame;

impl CameraSession {
    /// Завершены сабмиты до `completed`: импорты, семафоры ожидания и лизинги, ждущие завершения своей
    /// серии, освобождаются (без ожиданий GPU); залипший семафор экспорта заменяется, если пора.
    pub(super) fn retire_completed_work(&mut self, completed: SubmissionSerial) {
        self.importer.retire_completed(completed);
        self.waits_in_flight.retain(|(serial, _)| *serial > completed);
        self.stats.leases_released_by_completion += self.ledger.release_retiring_completed(completed) as u64;
        self.dual_cam.retire_completed(completed);
        self.bench.retire_completed(completed, self.viewfinder.headroom_mut());
        self.maintain_export_semaphore(completed);
    }

    /// Счётчики видоискателя и «изображение актуально» по итогу принятого сабмита.
    pub(super) fn note_submitted_viewfinder(&mut self, slot: usize, content: &Content, recorded: Recorded) {
        let luminance = self.params.current().map_or(
            isp_model::exposure::LuminanceWeights::new(0.2126, 0.7152, 0.0722),
            |params| params.scene_luminance_weights(),
        );
        let slot_frame = match (content, recorded) {
            (
                Content::IspNew {
                    identity,
                    light,
                    statistics,
                    exposure,
                    ..
                },
                Recorded::IspNew { processed: true, .. },
            ) => Some(SlotFrame {
                identity: *identity,
                light: *light,
                luminance,
                statistics: *statistics,
                exposure: *exposure,
            }),
            _ => None,
        };
        self.note_slot_frame(slot, slot_frame);
        // «Время железа»: ответы этой отправки (замер, вердикт, времена) принадлежат её кадру, был ли он обработан или
        // нет. Без новой работы кадра в отправке отвечать нечем.
        let answer_source = match (content, recorded) {
            (Content::IspNew { identity, .. }, Recorded::IspNew { .. })
                if self.viewfinder.journal().is_active() || self.answers.follows_schedule() =>
            {
                Some(AnswerSource {
                    frame: FrameKey {
                        seq: identity.sequence,
                        sensor_ns: identity.sensor_timestamp_nanos,
                    },
                    generation: self.stream_generation,
                })
            }
            _ => None,
        };
        self.answers.note_submitted(slot, answer_source);
        let counters = self.viewfinder.counters_mut();
        match recorded {
            Recorded::IspNew { processed, shown } => {
                if processed {
                    counters.frames_processed += 1;
                    if !shown
                        && matches!(content, Content::IspNew { plan, .. } if plan.presentation == IspPresentation::HideUntilColorKnown)
                    {
                        counters.frames_hidden_cold_start += 1;
                    }
                }
                self.isp_image_shown = processed && shown;
            }
            Recorded::Recompose { shown } => {
                if shown {
                    counters.recomposed += 1;
                }
                self.isp_image_shown = shown;
            }
            Recorded::Mosaic | Recorded::Black => self.isp_image_shown = false,
        }
    }

    /// Счётчики и «последний показанный» по итогу принятого сабмита.
    pub(super) fn note_submitted_content(
        &mut self,
        content: &Content,
        recorded: Recorded,
        change: FrameChange,
        new_lease: Option<&RawFrameLease>,
        outcome: &Result<GpuPresentOutcome, SwapchainError>,
    ) {
        let present_id = match outcome {
            Ok(
                GpuPresentOutcome::Presented { present_id }
                | GpuPresentOutcome::Suboptimal { present_id }
                | GpuPresentOutcome::Deferred { present_id },
            ) => Some(*present_id),
            Ok(GpuPresentOutcome::NeedsRecreate) | Err(_) => None,
        };
        let Some(present_id) = present_id else { return };
        let new_frame_shown = match recorded {
            Recorded::Mosaic => change == FrameChange::Replace,
            Recorded::IspNew { processed, shown } => processed && shown,
            Recorded::Recompose { .. } | Recorded::Black => false,
        };
        let redrawn = match recorded {
            Recorded::Mosaic => change == FrameChange::Keep && matches!(content, Content::Mosaic { .. }),
            Recorded::Recompose { shown } => shown,
            Recorded::IspNew { .. } | Recorded::Black => false,
        };
        match new_lease {
            Some(lease) if new_frame_shown => {
                let passport = lease.passport();
                self.stats.note_new_frame_presented(
                    PresentedCameraFrame {
                        sequence: passport.sequence.0,
                        sensor_timestamp_nanos: passport.sensor_timestamp.as_nanos(),
                        frame_number: passport.capture.details().map(|details| details.result.frame_number.0),
                        present_id,
                    },
                    self.history_capacity,
                );
            }
            _ if redrawn => self.stats.camera_frame_redraws += 1,
            _ => {}
        }
    }

    /// Итог экспорта fence: отдаём уходящие кадры основной и второй камер или ждём завершения серии.
    pub(super) fn finish_release_export(
        &mut self,
        exported: Result<GpuReleaseFence, GpuError>,
        serial: SubmissionSerial,
    ) {
        match exported {
            Ok(fence) => {
                self.stats.release_fences_exported += 1;
                let primary_retiring = self.ledger.has_retiring_leases();
                let secondary_retiring = self.dual_cam.has_retiring_leases();
                match (primary_retiring, secondary_retiring) {
                    (true, true) => match fence.try_clone() {
                        Ok(secondary_fence) => {
                            let waiting = self.ledger.release_retiring_after_fence(fence);
                            if waiting > 0 {
                                tracing::warn!(target: LOG_TARGET, waiting, "часть лизингов ждёт следующего fence");
                            }
                            self.dual_cam.release_retiring_after_fence(secondary_fence);
                        }
                        Err(error) => {
                            tracing::warn!(target: LOG_TARGET, %error, "dup release-fence второй камеры не удался");
                            let _ = self.ledger.release_retiring_after_fence(fence);
                        }
                    },
                    (true, false) => {
                        let waiting = self.ledger.release_retiring_after_fence(fence);
                        if waiting > 0 {
                            tracing::warn!(target: LOG_TARGET, waiting, "часть лизингов ждёт следующего fence");
                        }
                    }
                    (false, true) => self.dual_cam.release_retiring_after_fence(fence),
                    (false, false) => {}
                }
            }
            Err(error) => {
                self.stats.release_export_failures += 1;
                self.recovery.note_export_failed(serial);
                tracing::warn!(
                    target: LOG_TARGET,
                    %error,
                    "экспорт release-fence не удался: лизинги вернём по завершению серий сабмитов, без fence раньше не отпускаем"
                );
            }
        }
    }

    /// Заменяет залипший семафор экспорта (без ожиданий GPU).
    pub(super) fn maintain_export_semaphore(&mut self, completed: SubmissionSerial) {
        if self.recovery.on_frame(completed) != RecoveryStep::TryRecreate {
            return;
        }
        match ExportableSemaphore::new(&self.context) {
            Ok(fresh) => {
                self.export = fresh;
                self.recovery.note_recreate_result(true);
            }
            Err(error) => {
                self.recovery.note_recreate_result(false);
                tracing::warn!(target: LOG_TARGET, %error, "новый семафор экспорта не создан: повтор позже");
            }
        }
    }

    /// Поток неактивен, показанного кадра нет и GPU точно закончил всё отправленное — импорты не нужны.
    pub(super) fn release_imports_when_gpu_is_done(&mut self) {
        if self.ledger.is_empty() && self.tracker.everything_completed() && self.importer.imports_alive() > 0 {
            self.importer.release_all_imports_gpu_idle();
        }
    }
}
