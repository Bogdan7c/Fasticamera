//! Шаги фронталки `Dual-Cam` во взведённом видеопути (пакет P3): каждый кадр второй камеры — свой сабмит.
//!
//! Шаг: импорт и fence кадра фронталки → `SecondaryIspChain` → копия выхода в ячейку кольца → (простой задней и
//! запись) кадр кодера с меткой сенсора фронталки поверх удержанной размытой задней → сабмит со своим fence.
//! Пару к выходу задней выбирает её собственный шаг ([`super::video_steps`]) по правилам
//! `dual_cam::pairing`; тик показа фронталку не опрашивает.

use camera_contract::ids::LensFacing;
use gpu_vulkan::sync::QueueSubmission;
use isp_vulkan::viewfinder::gamut_for_display;
use shell_contract::clock::MonotonicNanos;

use super::super::dual_cam::pairing::{LeadDestination, LeadFrame};
use super::super::dual_cam::{EncoderFront, FrontStepPoll, PendingSecondaryFrame, PreparedSecondary};
use super::super::pipelines::CameraPipelines;
use super::super::video_path::encoder::{EncoderSource, PendingEncoderFrame};
use super::super::video_path::encoder_feed::{EncoderCopy, FeedDecision, FeedFrame};
use super::super::video_path::step_budget::{StepLoop, run_within_budget};
use super::super::video_path::step_ring::{ENCODER_LANES_PER_STEP, StepSlot};
use super::video_steps::SYNC_STAGE;
use super::{CameraSession, LOG_TARGET, SubmissionSerial};

impl CameraSession {
    /// Прогоняет шаги для всех кадров фронталки в её очереди. Без пар (`Dual-Cam` выключен) очередь
    /// вычерпывается и возвращается камере.
    pub(super) fn run_front_steps(&mut self, pipelines: &mut CameraPipelines, now: MonotonicNanos) {
        self.dual_cam.release_fronts_while_disabled();
        if !self.dual_cam.paired_fronts_active() {
            return;
        }
        // Как у задней камеры: граница шагов за пробуждение из конфига, остальное ждёт в очереди.
        let step_budget = self.video_path.switches().max_steps_per_wake;
        run_within_budget(step_budget, || {
            #[cfg(not(target_os = "android"))]
            self.settle_steps_before_next(pipelines);
            let slot = match self.video_path.armed().map(|armed| armed.try_next_step_slot()) {
                Some(Ok(Some(slot))) => slot,
                // Все слоты в полёте: кадры фронталки подождут в своей очереди до следующего пробуждения.
                Some(Ok(None)) | None => return StepLoop::Done,
                Some(Err(error)) => {
                    tracing::warn!(target: LOG_TARGET, %error, "состояние слота шага фронталки не прочитано");
                    return StepLoop::Done;
                }
            };
            self.collect_step_slot_if_due(pipelines, slot);
            let serial = self.tracker.next_serial();
            let (color_space, _) = self.step_display;
            let output_profile = self.video_path.active_output_profile(gamut_for_display(color_space));
            let fallback_white = self.white.current_white();
            let all_gpu_idle = self.tracker.everything_completed();
            match self
                .dual_cam
                .poll_front_step(serial, color_space, output_profile, fallback_white, all_gpu_idle)
            {
                FrontStepPoll::Frame(pending) => {
                    self.submit_front_step(pipelines, slot, pending, serial, now);
                    StepLoop::Next
                }
                // Отказ подготовки учтён и лизинг возвращён: следующий кадр очереди.
                FrontStepPoll::Failed => StepLoop::Next,
                FrontStepPoll::Empty | FrontStepPoll::StreamEnded => StepLoop::Done,
            }
        });
    }

    /// Запись и сабмит одного шага фронталки.
    fn submit_front_step(
        &mut self,
        pipelines: &CameraPipelines,
        slot: StepSlot,
        pending: Box<PendingSecondaryFrame>,
        serial: SubmissionSerial,
        now: MonotonicNanos,
    ) {
        let command_buffer = match self.video_path.armed_mut().map(|armed| armed.steps.begin(slot)) {
            Some(Ok(command_buffer)) => command_buffer,
            Some(Err(error)) => {
                tracing::warn!(target: LOG_TARGET, %error, "шаг фронталки не начат: кадр возвращён камере");
                self.dual_cam.note_front_step_failure();
                self.dual_cam
                    .release_unused_before_submit(PreparedSecondary::NewFrame(pending));
                return;
            }
            None => {
                self.dual_cam
                    .release_unused_before_submit(PreparedSecondary::NewFrame(pending));
                return;
            }
        };
        // Ведущие кадры идут в файл только при подключённом кодере; в превью они лишь освобождают очередь.
        let lead_destination = if self.video_path.is_recording() {
            LeadDestination::File
        } else {
            LeadDestination::PreviewOnly
        };
        let Some(recorded) = self.dual_cam.record_front_step(
            command_buffer,
            slot.resource_slot,
            &pending,
            ENCODER_LANES_PER_STEP,
            lead_destination,
        ) else {
            // Отказ записи уже учтён координатором.
            if let Some(armed) = self.video_path.armed_mut() {
                armed.steps.abandon(slot);
            }
            self.dual_cam
                .on_submit_not_submitted(slot.resource_slot, PreparedSecondary::NewFrame(pending));
            return;
        };
        let encoder_frames = self.record_lead_encoder_frames(pipelines, command_buffer, slot, &recorded.lead, now);
        #[cfg(not(target_os = "android"))]
        if let Some(encoder) = self.video_path.encoder_mut() {
            encoder.record_frame_sum_copies(command_buffer, &encoder_frames);
        }
        let prepared = PreparedSecondary::NewFrame(pending);
        let wants_export = self.dual_cam.needs_release_fence(&prepared) && self.recovery.can_export();
        let mut submission = QueueSubmission::new();
        if let Some(front_wait) = prepared.wait_semaphore() {
            submission = submission.wait_for_imported_fence(front_wait, SYNC_STAGE);
        }
        for frame in &encoder_frames {
            submission = submission
                .wait_binary_handle(frame.acquired.acquire_semaphore, frame.acquire_wait_stage)
                .signal_binary_handle(frame.acquired.render_finished_semaphore, SYNC_STAGE);
        }
        if wants_export {
            submission = submission.signal_for_export(&self.export, SYNC_STAGE);
        }
        let submitted = match self.video_path.armed_mut() {
            Some(armed) => armed.steps.submit(slot, submission, &self.gpu_done),
            None => return,
        };
        match submitted {
            Ok(mut work) => {
                let exported = work
                    .take_release_signal()
                    .map(gpu_vulkan::sync::PendingReleaseSignal::export);
                self.tracker.note_submitted(slot.resource_slot, serial);
                // Слот шага фронталки не несёт кадра видоискателя (итоги AE/AWB задней тут не собираются).
                self.note_slot_frame_index(slot.resource_slot, None);
                self.note_slot_frame(slot.resource_slot, None);
                self.dual_cam.on_submit_succeeded(prepared, serial);
                if let Some(export_result) = exported {
                    self.finish_release_export(export_result, serial);
                }
                // Новый кадр карточки — экрану есть что показать.
                self.unchanged.note_scene_changed();
                let presented = self.present_step_encoder_frames(slot, encoder_frames, now);
                self.dual_cam
                    .note_lead_outcomes(&recorded.lead, &presented.written_live_ts);
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "сабмит шага фронталки не принят: кадр возвращён камере");
                self.viewfinder.video_probe_mut().note_step_submit_failure();
                self.dual_cam.note_front_step_failure();
                self.dual_cam.front_step_not_submitted(recorded.slot);
                self.dual_cam.on_submit_not_submitted(slot.resource_slot, prepared);
                if let Some(encoder) = self.video_path.encoder_mut() {
                    encoder.on_step_not_submitted(encoder_frames, &mut self.viewfinder);
                }
                self.dual_cam.note_lead_outcomes(&recorded.lead, &[]);
            }
        }
    }

    /// Простой задней: кадры очереди ведения идут в файл (если идёт запись) с метками своего сенсора, задняя —
    /// удержанный размытый последний выход (как принято в сессии 09). Каждый кадр — своя полоса кодера шага.
    fn record_lead_encoder_frames(
        &mut self,
        pipelines: &CameraPipelines,
        command_buffer: ash::vk::CommandBuffer,
        slot: StepSlot,
        lead: &[LeadFrame],
        now: MonotonicNanos,
    ) -> Vec<PendingEncoderFrame> {
        let mut pending = Vec::new();
        if lead.is_empty() || self.video_path.encoder_mut().is_none() {
            return pending;
        }
        let primary_initial = self.primary_encoder_initial_orientation(pipelines);
        let blur_px = self.dual_cam.primary_display_blur_px(true, now.as_nanos());
        for (lane_copy, frame) in lead.iter().enumerate() {
            if let Some(recorded) = self.record_lead_encoder_frame(
                pipelines,
                command_buffer,
                slot.encoder_lane(lane_copy),
                *frame,
                primary_initial,
                blur_px,
                now,
            ) {
                pending.push(recorded);
            }
        }
        pending
    }

    /// Один ведущий кадр фронталки в кодер.
    #[expect(
        clippy::too_many_arguments,
        reason = "кадр шага, полоса кодера и общие для шага поворот/размытие"
    )]
    fn record_lead_encoder_frame(
        &mut self,
        pipelines: &CameraPipelines,
        command_buffer: ash::vk::CommandBuffer,
        lane: usize,
        frame: LeadFrame,
        primary_initial: camera_contract::geometry::SensorOrientation,
        blur_px: f32,
        now: MonotonicNanos,
    ) -> Option<PendingEncoderFrame> {
        // Кадр стоит на месте кадра задней (ведущая роль файла), поэтому он не удваивается как фронтальный.
        let feed = FeedFrame {
            sensor_ts_ns: frame.front_ts_ns,
            facing: LensFacing::Back,
            stream: self.stream_generation.0,
        };
        let encoder = self.video_path.encoder_mut()?;
        if encoder.is_failed() {
            return None;
        }
        let plan = match encoder.feed_mut().plan(feed) {
            FeedDecision::Write(plan) => plan,
            FeedDecision::Skip(_) => {
                self.viewfinder
                    .video_probe_mut()
                    .note_feed_counters(encoder.feed().counters());
                return None;
            }
            FeedDecision::NonMonotonic(_) => {
                self.viewfinder.video_probe_mut().note_drop(
                    shell_contract::video_probe::VideoProbeDropReason::NonMonotonic,
                    Some(frame.front_ts_ns),
                    None,
                );
                // Журнал: у кадра фронталки номера `seq` здесь нет — ключ только метка сенсора.
                self.viewfinder.journal().frame_lost(
                    super::super::journal::loss::FrameLoss::new(frame_journal::record::FrameLostReason::NonMonotonic)
                        .with_sensor_ns(frame.front_ts_ns),
                );
                self.viewfinder
                    .video_probe_mut()
                    .note_feed_counters(encoder.feed().counters());
                return None;
            }
        };
        let extent = encoder.target_extent();
        // Ведущий кадр стоит на удержанной размытой задней: основа — картинка «для показа» (при половинном превью
        // полного кадра у шага нет, а размытому слою его и не нужно, как заполнителям паузы).
        let primary_source = pipelines.live_shown_frame_source()?;
        let (base, pip, card) = self.dual_cam.resolve_encoder_pip(
            primary_source,
            extent,
            primary_initial,
            blur_px,
            EncoderFront::Retained(frame.slot),
        )?;
        let source = EncoderSource::Pip { base, pip, card };
        self.video_path.encoder_mut()?.record_copy(
            command_buffer,
            lane,
            &source,
            EncoderCopy::Primary,
            Some(feed),
            plan.primary_pts_ns,
            None,
            now.as_nanos(),
            &mut self.viewfinder,
        )
    }
}
