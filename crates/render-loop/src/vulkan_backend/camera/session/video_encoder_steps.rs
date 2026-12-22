//! Кормление кодера в шагах видео (D1 §3): копии кадра по правилам `EncoderFeed`, показ копий после сабмита и
//! отключение кодера после стопа. Заполнитель переворота — в `video_filler_steps.rs`.

use super::super::pipelines::video_chain::pictures::FullPictureAge;

use shell_contract::clock::MonotonicNanos;

use super::super::dual_cam::encoder_front_for_rear;
use super::super::pipelines::CameraPipelines;
use super::super::video_path::encoder::{EncoderSource, PendingEncoderFrame, PresentReport, passthrough_source};
use super::super::video_path::encoder_feed::{EncoderCopy, WritePlan};
use super::super::video_path::image_reservation::ImageReservation;
use super::super::video_path::state::ArmedPath;
use super::super::video_path::step_ring::{STEP_DRAIN_TIMEOUT, StepSlot};
use super::super::video_path::teardown::{QuiesceOutcome, StepQuiesce};
use super::CameraSession;
use super::video_steps::StepFrame;
use crate::step_mode::decision_instant;
use crate::viewfinder::VideoPathPhase;

impl CameraSession {
    /// Основной (видимый) кадр в кодер по плану, посчитанному ДО ISP ([`CameraSession::record_encoder_before_isp`]).
    /// Дубль предыдущего кадра и заполнитель вместо скрытого пишутся до ISP, здесь — только сам кадр.
    pub(super) fn record_step_encoder(
        &mut self,
        pipelines: &CameraPipelines,
        command_buffer: ash::vk::CommandBuffer,
        slot: StepSlot,
        frame: &StepFrame,
        plan: WritePlan,
        now: MonotonicNanos,
    ) -> Vec<PendingEncoderFrame> {
        let primary_initial = self.primary_encoder_initial_orientation(pipelines);
        let Some(encoder) = self.video_path.encoder_mut() else {
            return Vec::new();
        };
        if encoder.is_failed() {
            return Vec::new();
        }
        let extent = encoder.target_extent();
        // Метка уже занята кадрами фронталки, писавшимися на простое задней: выход в файл не идёт (учтён в парах).
        let Some(front) = encoder_front_for_rear(frame.front) else {
            return Vec::new();
        };
        let source = match pipelines
            .live_video_source(FullPictureAge::LatestOnly)
            .and_then(|primary| {
                self.dual_cam
                    .resolve_encoder_pip(primary, extent, primary_initial, 0.0, front)
            }) {
            Some((base, pip, card)) => EncoderSource::Pip { base, pip, card },
            None => match pipelines.live_file_frame_source(extent, FullPictureAge::LatestOnly) {
                Some((source, window)) => passthrough_source(source, window),
                None => {
                    // Картинки для кодера нет: выход в файл не идёт, но не молча — счётчик `source_unavailable`.
                    if let Some(encoder) = self.video_path.encoder_mut() {
                        encoder.feed_mut().note_source_unavailable();
                        self.viewfinder
                            .video_probe_mut()
                            .note_feed_counters(encoder.feed().counters());
                    }
                    return Vec::new();
                }
            },
        };
        let Some(encoder) = self.video_path.encoder_mut() else {
            return Vec::new();
        };
        encoder
            .record_copy(
                command_buffer,
                slot.encoder_lane(0),
                &source,
                EncoderCopy::Primary,
                Some(frame.feed),
                plan.primary_pts_ns,
                Some(frame.identity.sequence),
                now.as_nanos(),
                &mut self.viewfinder,
            )
            .map(|mut pending| {
                // Приход кадра камеры нужен измерителю «от прихода до постановки в кодер».
                pending.arrived_at = Some(frame.arrived_at);
                pending
            })
            .into_iter()
            .collect()
    }

    /// Ждёт ли шаг картинку кодера: `true` — свободной картинки нет, кадр остаётся в очереди видоискателя и шаг
    /// повторится на следующем пробуждении, а ISP не тратится на кадр, который кодер не примет. Вопрос задаётся,
    /// только когда в очереди есть кадр: пустая очередь ничего не ждёт. Предела ожидания нет: очередь достаточно
    /// глубока, а если она всё же переполнилась, потерю «кодер занят» считает `note_frame_evicted_from_queue`.
    pub(super) fn step_waits_for_encoder_image(&mut self, slot: StepSlot) -> bool {
        if !self.frames.has_queued_frame() {
            return false;
        }
        let Some(encoder) = self.video_path.encoder_mut() else {
            return false;
        };
        match encoder.reserve_image(slot.encoder_lane(0)) {
            ImageReservation::NotNeeded | ImageReservation::Reserved => false,
            ImageReservation::WaitForImage => {
                self.viewfinder.video_probe_mut().note_step_waited_for_encoder_image();
                true
            }
        }
    }

    /// Показывает картинки кодера тех шагов, которые GPU уже закончил. Вызывается на каждом пробуждении потока и
    /// перед выдачей очередного слота шага: показ завершённого шага не ждёт GPU (см. `DeferredPresents`).
    pub(super) fn present_finished_encoder_steps(&mut self) {
        let Some(armed) = self.video_path.armed_mut() else {
            return;
        };
        let ArmedPath { steps, encoder, .. } = armed;
        if let Some(encoder) = encoder.as_mut() {
            encoder.present_finished_steps(|step_index| steps.is_step_finished(step_index), &mut self.viewfinder);
        }
    }

    /// Сабмит шага принят: копии кадра поставлены в кодер (показ — после завершения шага).
    pub(super) fn present_step_encoder_frames(
        &mut self,
        slot: StepSlot,
        pending: Vec<PendingEncoderFrame>,
        now: MonotonicNanos,
    ) -> PresentReport {
        let Some(encoder) = self.video_path.encoder_mut() else {
            return PresentReport::default();
        };
        let report = encoder.present_submitted(slot, pending, now.as_nanos(), &mut self.viewfinder);
        for _ in 0..report.pip_presented {
            self.dual_cam.note_encoder_pip_composed();
        }
        report
    }

    /// Стоп дописал хвост (или хвост завис дольше срока): кодер закрывается, как только шаги завершились на GPU.
    /// Ожидание — по частям, на пробуждениях потока: пока кольцо не простаивает, новые шаги не отправляются
    /// (`ArmedPath::blocks_new_steps`), а поток не спит (FixB2 #14).
    pub(super) fn finish_encoder_after_stop(&mut self, now: MonotonicNanos) {
        let Some(armed) = self.video_path.armed_mut() else {
            return;
        };
        let Some(encoder) = armed.encoder.as_mut() else {
            return;
        };
        if armed.encoder_close.is_none() {
            let timed_out = encoder.feed_mut().stop_tail_timed_out(now.as_nanos());
            if timed_out {
                // Журнал: хвост стопа завис дольше срока, кодер отключается по сроку; факты — чего не хватило файлу.
                self.viewfinder
                    .journal()
                    .event(encoder.feed().stop_tail_facts().into_event());
            }
            let failed_while_stopping = encoder.is_failed() && encoder.feed().is_stopping();
            if !(encoder.feed().is_finished() || timed_out || failed_while_stopping) {
                return;
            }
            armed.encoder_close = Some(StepQuiesce::begin(decision_instant(&self.time)));
        }
        let Some(quiesce) = armed.encoder_close else {
            return;
        };
        let steps_idle = match quiesce.poll(armed.steps.is_idle(), decision_instant(&self.time), STEP_DRAIN_TIMEOUT) {
            QuiesceOutcome::Waiting => return,
            QuiesceOutcome::Idle => true,
            QuiesceOutcome::TimedOut => false,
        };
        armed.encoder_close = None;
        let Some(encoder) = armed.take_encoder(&mut self.viewfinder) else {
            return;
        };
        encoder.close(steps_idle, &mut self.viewfinder);
        self.viewfinder
            .video_probe_mut()
            .note_encoder_detached(VideoPathPhase::Armed);
    }
}
