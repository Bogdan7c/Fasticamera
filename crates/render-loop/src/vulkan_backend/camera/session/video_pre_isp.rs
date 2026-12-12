//! Копии кадра в кодер, которые обязаны лечь в командный буфер шага ДО прохода ISP (D1 §3, правки FixB2 #11 и #13).
//!
//! У видеоцепочки ОДНА выходная картинка: проход ISP шага перезаписывает её картинкой нового кадра. Две копии
//! описывают не новый кадр, а прошлый, и поэтому читают картинку до перезаписи (команды буфера исполняются по порядку):
//! * **Дубль кадра фронтальной камеры** (файл 50/60): слот дубля решается по метке ЭТОГО кадра (строго раньше неё —
//!   пишется), а картинка дубля — прошлый выход цепочки.
//! * **Заполнитель вместо скрытого кадра**: экран прячет кадр (чёрный или удержание после переворота, холодный
//!   баланс белого), значит в файле его быть не должно. На его метку пишется размытый заполнитель из последнего
//!   выхода, который экран показывал. Если такого выхода нет (путь только взведён, прошлый кадр тоже был спрятан),
//!   кадр в файл не идёт и считается (`hidden_frames_unfilled`): спрятанную картинку в файл не кладём никогда.
//!
//! Обычный (видимый) кадр пишется после ISP — [`CameraSession::record_step_encoder`].

use super::super::pipelines::video_chain::pictures::FullPictureAge;
use frame_journal::record::FrameLostReason;
use shell_contract::clock::MonotonicNanos;
use shell_contract::video_probe::VideoProbeDropReason;

use super::super::journal::loss::FrameLoss;
use super::super::pipelines::CameraPipelines;
use super::super::video_path::encoder::{PendingEncoderFrame, passthrough_source};
use super::super::video_path::encoder_feed::{EncoderCopy, FeedDecision, FeedFrame, WritePlan};
use super::super::video_path::step_ring::StepSlot;
use super::super::video_path::transition_filler::HIDDEN_FRAME_BLUR_PX;
use super::{CameraSession, LOG_TARGET};

/// Что кадр шага должен записать в кодер.
#[derive(Debug, Clone, Copy)]
pub(super) enum StepVisibility {
    /// Экран показывает этот кадр: он идёт в файл как есть.
    Shown,
    /// Экран прячет этот кадр: в файл идёт заполнитель на его метке.
    HiddenByScreen,
}

/// Кадр шага, для которого записываются копии до ISP: что за кадр, какой его порядковый номер и видит ли его экран.
#[derive(Debug, Clone, Copy)]
pub(super) struct PreIspFrame {
    /// Метка, направление камеры и поток кадра (вход правил кормления кодера).
    pub feed: FeedFrame,
    /// Номер кадра в потоке (для учёта пропусков).
    pub sequence: u64,
    /// Видит ли экран этот кадр.
    pub visibility: StepVisibility,
}

/// Итог записи копий до ISP.
#[derive(Default)]
pub(super) struct PreIspEncoder {
    /// Копии, записанные до ISP (дубль предыдущего кадра, заполнитель вместо скрытого).
    pub pending: Vec<PendingEncoderFrame>,
    /// План живого кадра, который пишется после ISP. `None` — кадр в файл не идёт (пропущен, скрыт, сбой кодера).
    pub live_plan: Option<WritePlan>,
}

impl CameraSession {
    /// Хранит ли путь копию последнего показанного кадра (после неё заполнять скрытые кадры есть чем).
    fn holds_shown_frame(&self) -> bool {
        self.video_path
            .armed()
            .is_some_and(|armed| armed.shown_frame.holds_shown_frame())
    }

    /// Копирует показанный выход цепочки в хранитель. Отказ копии не молчит: журнал, а скрытые кадры без картинки
    /// посчитает `hidden_frames_unfilled` (первый кадр отрезка при этом ещё берёт живой выход, он не перезаписан).
    fn retain_shown_frame(&mut self, pipelines: &mut CameraPipelines, command_buffer: ash::vk::CommandBuffer) {
        let Some(armed) = self.video_path.armed_mut() else {
            return;
        };
        if let Err(error) = armed
            .shown_frame
            .retain_output(&self.context, pipelines, command_buffer)
        {
            tracing::warn!(target: LOG_TARGET, %error, "копия показанного кадра не записана: скрытые кадры без заполнителя");
        }
    }

    /// Планирует запись кадра и записывает копии, которым нужна картинка ДО ISP. Вызывается перед `record_step_isp`.
    pub(super) fn record_encoder_before_isp(
        &mut self,
        pipelines: &mut CameraPipelines,
        command_buffer: ash::vk::CommandBuffer,
        slot: StepSlot,
        frame: PreIspFrame,
        now: MonotonicNanos,
    ) -> PreIspEncoder {
        let PreIspFrame {
            feed,
            sequence,
            visibility,
        } = frame;
        let primary_initial = self.primary_encoder_initial_orientation(pipelines);
        let previous_visible = self.video_path.previous_output_visible();
        let Some(encoder) = self.video_path.encoder_mut() else {
            return PreIspEncoder::default();
        };
        if encoder.is_failed() {
            return PreIspEncoder::default();
        }
        let plan = match encoder.feed_mut().plan(feed) {
            FeedDecision::Write(plan) => plan,
            FeedDecision::Skip(_) => {
                self.viewfinder
                    .video_probe_mut()
                    .note_feed_counters(encoder.feed().counters());
                return PreIspEncoder::default();
            }
            FeedDecision::NonMonotonic(_) => {
                self.viewfinder.video_probe_mut().note_drop(
                    VideoProbeDropReason::NonMonotonic,
                    Some(feed.sensor_ts_ns),
                    Some(sequence),
                );
                self.viewfinder.journal().frame_lost(
                    FrameLoss::new(FrameLostReason::NonMonotonic)
                        .with_seq(sequence)
                        .with_sensor_ns(feed.sensor_ts_ns),
                );
                self.viewfinder
                    .video_probe_mut()
                    .note_feed_counters(encoder.feed().counters());
                return PreIspEncoder::default();
            }
        };
        let extent = encoder.target_extent();
        let mut pending = Vec::new();
        // Дубль ПРЕДЫДУЩЕГО кадра: слот строго раньше метки этого кадра. Картинка — прошлый выход цепочки.
        if let Some(duplicate_pts_ns) = plan.owed_duplicate_pts_ns {
            let source = previous_visible
                .then(|| pipelines.live_file_frame_source(extent, FullPictureAge::LatestOnly))
                .flatten()
                .map(|(source, window)| passthrough_source(source, window));
            match (source, self.video_path.encoder_mut()) {
                (Some(source), Some(encoder)) => {
                    if let Some(recorded) = encoder.record_copy(
                        command_buffer,
                        slot.encoder_lane(1),
                        &source,
                        EncoderCopy::FrontDuplicate,
                        None,
                        duplicate_pts_ns,
                        None,
                        now.as_nanos(),
                        &mut self.viewfinder,
                    ) {
                        pending.push(recorded);
                    }
                }
                (None, Some(encoder)) => encoder.feed_mut().note_source_unavailable(),
                (_, None) => {}
            }
        }
        match visibility {
            StepVisibility::Shown => PreIspEncoder {
                pending,
                live_plan: Some(plan),
            },
            StepVisibility::HiddenByScreen => {
                self.record_hidden_frame_filler(
                    pipelines,
                    command_buffer,
                    slot,
                    feed,
                    sequence,
                    plan.primary_pts_ns,
                    primary_initial,
                    previous_visible,
                    now,
                    &mut pending,
                );
                PreIspEncoder {
                    pending,
                    live_plan: None,
                }
            }
        }
    }

    /// Вместо скрытого экраном кадра на его метку пишется размытый заполнитель (или, если показанного выхода нет,
    /// кадр считается и в файл не идёт).
    #[expect(
        clippy::too_many_arguments,
        reason = "один скрытый кадр: куда (буфер, слот), что (метка, источник) и учёт"
    )]
    fn record_hidden_frame_filler(
        &mut self,
        pipelines: &mut CameraPipelines,
        command_buffer: ash::vk::CommandBuffer,
        slot: StepSlot,
        feed: FeedFrame,
        sequence: u64,
        pts_ns: i64,
        primary_initial: camera_contract::geometry::SensorOrientation,
        previous_visible: bool,
        now: MonotonicNanos,
        pending: &mut Vec<PendingEncoderFrame>,
    ) {
        let extent = match self.video_path.encoder_mut() {
            Some(encoder) => encoder.target_extent(),
            None => return,
        };
        // Вход в скрытый отрезок: выход цепочки ещё содержит показанный кадр, а проход ISP этого шага его перезапишет.
        // Копия делается один раз; все скрытые кадры отрезка (и заполнитель переворота) читают её (FixB2 #13).
        if previous_visible && !self.holds_shown_frame() {
            self.retain_shown_frame(pipelines, command_buffer);
        }
        let source = (previous_visible || self.holds_shown_frame())
            .then(|| self.filler_encoder_source(pipelines, extent, primary_initial, HIDDEN_FRAME_BLUR_PX))
            .flatten();
        let Some(encoder) = self.video_path.encoder_mut() else {
            return;
        };
        let Some(source) = source else {
            encoder.feed_mut().note_hidden_frame_unfilled();
            self.viewfinder
                .video_probe_mut()
                .note_feed_counters(encoder.feed().counters());
            self.viewfinder.video_probe_mut().note_drop(
                VideoProbeDropReason::RenderNotLive,
                Some(feed.sensor_ts_ns),
                Some(sequence),
            );
            self.viewfinder.journal().frame_lost(
                FrameLoss::new(FrameLostReason::RenderNotLive)
                    .with_seq(sequence)
                    .with_sensor_ns(feed.sensor_ts_ns),
            );
            return;
        };
        if let Some(recorded) = encoder.record_copy(
            command_buffer,
            slot.encoder_lane(0),
            &source,
            EncoderCopy::HiddenFrameFiller,
            Some(feed),
            pts_ns,
            Some(sequence),
            now.as_nanos(),
            &mut self.viewfinder,
        ) {
            pending.push(recorded);
        }
    }
}
