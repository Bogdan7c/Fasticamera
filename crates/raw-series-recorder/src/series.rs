//! Стадия A конвейера: одна идущая серия — окно, подача гироскопа, учёт кадров и подготовка кадров
//! в ячейки. Писателем серии владеет стадия B ([`crate::flash_stage`]).
//!
//! # Инварианты
//! * Каждый вынутый из очереди кадр возвращается камере: сразу после копии в ячейку
//!   (`give_back_unused`, не дожидаясь флеша) или стражем при ошибке и панике.
//! * Любая потеря названа: пропуск очереди, ошибка чтения буфера, несовпадение формы буфера.
//!   Ошибка ЗАПИСИ отравляет писатель (формат серии), поэтому она не пропуск, а конец серии
//!   с исходом «нет места» / «ошибка записи»; подготовленные, но не записанные кадры в журнал не
//!   попадают (см. инварианты стадии B).
//! * `accounted_frames` = отданные на запись + названные пропуски; по нему закрывается серия «по кадрам».
//! * Все события журнала уходят стадии B через один упорядоченный канал.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use raw_frame_stream::{
    CameraLossBeforeFrame, DefectReason, StreamDefect, StreamInterruption, StreamInterruptionCause,
};
use raw_series::{
    CameraLostFrames, ClosingFacts, FrameHeader, Interruption, InterruptionCause, SeriesId, SeriesTermination,
    SeriesWriteError, SkipReason, SkippedFrame, StagedFrame,
};
use shell_contract::motion::GyroSample;

use crate::environment::collect_facts;
use crate::flash_stage::{CellPoll, FlashStage};
use crate::frame_timing::{FramePhase, FrameTimings};
use crate::gyro_feed::{GyroFeed, GyroSink, TailOutcome};
use crate::lease_guard::LeaseGuard;
use crate::ports::StreamLossTotals;
use crate::status::{GyroTailState, LastSeries, RecordingProgress, SeriesResult};
use crate::window::{SeriesWindow, WindowPlace};
use crate::worker::RecorderContext;

/// Что делать серии дальше.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    Continue,
    End(SeriesTermination),
}

/// Что вышло из попытки подготовить кадр в ячейку.
enum FrameStaging {
    /// Кадр лежит в ячейке и готов к записи.
    Staged,
    /// Кадр прочитать нельзя или он не той формы: пропуск `BufferReadFailed`, серия продолжается.
    Unreadable(String),
}

pub(crate) struct RecordingSeries {
    pub(crate) series_id: SeriesId,
    pub(crate) directory: PathBuf,
    /// Стадия B: владеет писателем и пишет ячейки на флеш.
    flash: FlashStage,
    /// Свободная ячейка для следующего кадра (берётся у пула ДО ожидания кадра).
    spare_cell: Option<StagedFrame>,
    window: SeriesWindow,
    gyro: GyroFeed,
    accounted_frames: u64,
    /// Названные пропуски (в журнал отправлены стадии B).
    skipped_frames: u64,
    last_timestamp: SensorTimestamp,
    /// Счётчик исчерпаний пула в момент начала серии (итог — разность, см. `StreamLossTotals`).
    losses_at_start: StreamLossTotals,
    /// Потери камеры МЕЖДУ кадрами серии: сумма «потеряно перед кадром» по кадрам окна, кроме первого
    /// (как офлайн `TimestampGaps` видит дыры по меткам самой серии).
    camera_lost_frames: u64,
    /// Где поток записи тратит бюджет кадра (сводка — в лог при закрытии).
    timings: FrameTimings,
}

/// Подача гироскопа в серию через упорядоченный канал стадии B.
struct GyroToFlash<'stage>(&'stage FlashStage);

impl GyroSink for GyroToFlash<'_> {
    fn append(&mut self, samples: &[GyroSample]) -> Result<(), SeriesWriteError> {
        // Причина остановки лежит у стадии B (`stopped_termination`); писателю здесь важен сам отказ.
        self.0.submit_gyro(samples).map_err(|_| SeriesWriteError::Poisoned)
    }
}

/// Причина закрытия серии → исход в манифесте. Нехватка места отделена от прочих сбоев записи.
pub(crate) fn termination_for_write_error(error: &SeriesWriteError) -> SeriesTermination {
    if error.is_out_of_space() {
        SeriesTermination::OutOfSpace
    } else {
        SeriesTermination::WriteFailed {
            message: error.to_string(),
        }
    }
}

/// Прерывание потока → причина обрыва серии (решение владельца DN19: обрыв — исход, а не ошибка).
/// `StreamEnded` значит «поток закончили, камеры больше нет» (камеру закрыли или отключили);
/// `StandbyPromoted` — показ перешёл на другую (тёплую) камеру без остановки.
pub(crate) fn interruption_cause_of(cause: StreamInterruptionCause) -> InterruptionCause {
    match cause {
        StreamInterruptionCause::StreamRestarted => InterruptionCause::StreamRestarted,
        StreamInterruptionCause::StreamEnded => InterruptionCause::CameraDisconnected,
        StreamInterruptionCause::StandbyPromoted => InterruptionCause::CameraSwitched,
    }
}

impl RecordingSeries {
    pub(crate) fn new(
        series_id: SeriesId,
        directory: PathBuf,
        flash: FlashStage,
        window: SeriesWindow,
        gyro: GyroFeed,
        losses_at_start: StreamLossTotals,
    ) -> Self {
        Self {
            series_id,
            directory,
            flash,
            spare_cell: None,
            last_timestamp: window.first_timestamp(),
            window,
            gyro,
            accounted_frames: 0,
            skipped_frames: 0,
            losses_at_start,
            camera_lost_frames: 0,
            timings: FrameTimings::default(),
        }
    }

    /// Ход серии для плашки.
    pub(crate) fn progress(&self) -> RecordingProgress {
        RecordingProgress {
            series_id: self.series_id.clone(),
            frames_written: self.flash.frames_written(),
            frames_skipped: self.skipped_frames,
            elapsed: self
                .last_timestamp
                .duration_since(self.window.first_timestamp())
                .unwrap_or(Duration::ZERO),
            target: self.window.target(),
        }
    }

    /// Серия «по кадрам» набрала своё число (записанные + пропуски).
    pub(crate) fn is_complete(&self) -> bool {
        self.window.is_fully_accounted(self.accounted_frames)
    }

    /// Берёт у пула ячейку под следующий кадр. Зовётся ДО ожидания кадра: пока ячейки заняты флешем,
    /// кадры копятся в очереди «ни одного молча» и при её переполнении становятся пропусками
    /// `QueueOverflow`. Ждёт не дольше `staging_wait_timeout`: дольше значит, что флеш встал.
    pub(crate) fn await_free_cell(&mut self, context: &RecorderContext) -> Step {
        if self.spare_cell.is_some() {
            return Step::Continue;
        }
        if let CellPoll::Cell(cell) = self.flash.take_free_cell(Duration::ZERO) {
            self.spare_cell = Some(cell);
            return Step::Continue;
        }
        let started = Instant::now();
        loop {
            if let Some(failure) = self.flash.failure() {
                return Step::End(failure);
            }
            match self.flash.take_free_cell(context.config.wait_tick()) {
                CellPoll::Cell(cell) => {
                    self.spare_cell = Some(cell);
                    self.timings.record(FramePhase::WaitForCell, started.elapsed());
                    return Step::Continue;
                }
                CellPoll::FlashStopped => return Step::End(self.flash.stopped_termination()),
                CellPoll::Pending => {
                    if context.shared.is_cancel_requested() {
                        return Step::End(SeriesTermination::Cancelled);
                    }
                    if started.elapsed() >= context.config.staging_wait_timeout() {
                        return Step::End(SeriesTermination::WriteFailed {
                            message: format!(
                                "запись на флеш не вернула ячейку за {} мс: накопитель встал",
                                context.config.staging_wait_timeout_ms
                            ),
                        });
                    }
                }
            }
        }
    }

    /// Обрабатывает кадр из очереди. Кадр вернётся камере при любом исходе.
    pub(crate) fn process_frame(&mut self, context: &RecorderContext, guard: LeaseGuard) -> Step {
        let passport = guard.lease().passport();
        let (sequence, timestamp, capture) = (passport.sequence, passport.sensor_timestamp, passport.capture);
        if self.window.place_of(sequence, timestamp) == WindowPlace::Beyond {
            // Кадр за границей — не потеря: он просто не наш. Серия закрыта; дыра перед ним — уже после серии.
            guard.give_back_unused();
            return Step::End(SeriesTermination::ReachedRequestedLength);
        }
        // Кадр серии (записан он или станет пропуском): потеря перед ним — внутри серии.
        self.tally_camera_loss(sequence, guard.lease().camera_loss_before());
        let Some(mut cell) = self.spare_cell.take() else {
            // Рабочий цикл берёт ячейку до ожидания кадра; сюда без неё не попасть.
            guard.give_back_unused();
            return Step::End(SeriesTermination::WriteFailed {
                message: "нарушен порядок: кадр получен без свободной ячейки".to_owned(),
            });
        };
        self.last_timestamp = self.last_timestamp.max(timestamp);
        let header = FrameHeader {
            sequence,
            sensor_timestamp: timestamp,
            capture,
        };
        let stage_started = Instant::now();
        let outcome = self.stage_through_port(context, &guard, &mut cell);
        self.timings.record(FramePhase::StageFrame, stage_started.elapsed());
        // Байты уже скопированы в ячейку (или кадр нечитаем): буфер камеры возвращается сразу,
        // не дожидаясь флеша — ради этого и нужен конвейер.
        guard.give_back_unused();
        match outcome {
            FrameStaging::Staged => {
                if let Err(termination) = self.flash.submit_frame(header, cell) {
                    return Step::End(termination);
                }
            }
            FrameStaging::Unreadable(message) => {
                self.spare_cell = Some(cell);
                tracing::warn!(sequence = sequence.0, %message, "рекордер серий: кадр не прочитан, пропуск назван");
                if let Err(termination) = self.skip(sequence, timestamp, SkipReason::BufferReadFailed) {
                    return Step::End(termination);
                }
            }
        }
        self.accounted_frames += 1;
        let tail_started = Instant::now();
        let step = self.after_frame();
        self.timings.record(FramePhase::AfterFrame, tail_started.elapsed());
        step
    }

    /// Читает буфер через порт и готовит кадр в ячейку. Форма буфера сверяется с раскладкой серии:
    /// кадр другой формы (смена потока без события) не должен попасть в файл с чужими смещениями.
    fn stage_through_port(
        &mut self,
        context: &RecorderContext,
        guard: &LeaseGuard,
        cell: &mut StagedFrame,
    ) -> FrameStaging {
        let layout = self.flash.buffer_layout();
        let stager = self.flash.stager();
        let mut shape_problem: Option<String> = None;
        let mut stage_result: Option<Result<(), SeriesWriteError>> = None;
        let read = context.frame_bytes.with_frame_bytes(guard.lease(), &mut |frame| {
            let same_shape = frame.bytes.len() as u64 == layout.buffer_bytes
                && frame.row_stride_bytes == layout.row_stride_bytes
                && frame.width == layout.width
                && frame.height == layout.height;
            if !same_shape {
                shape_problem = Some(format!(
                    "буфер кадра {}×{} шаг {} Б ({} Б), а серия записана с {}×{} шаг {} Б ({} Б)",
                    frame.width,
                    frame.height,
                    frame.row_stride_bytes,
                    frame.bytes.len(),
                    layout.width,
                    layout.height,
                    layout.row_stride_bytes,
                    layout.buffer_bytes,
                ));
                return;
            }
            stage_result = Some(stager.stage_frame(frame.bytes, cell).map(|_| ()));
        });
        // Результат подготовки главнее ответа порта: если замыкание уже сработало, кадр либо лёг
        // в ячейку, либо подготовка отвергла его, и «пропуск чтения» продублировал бы причину.
        // Ошибку порта после вызова замыкания не глотаем: логируем.
        match (read, shape_problem, stage_result) {
            (read, None, Some(staged)) => {
                if let Err(failure) = read {
                    tracing::warn!(
                        message = %failure.message,
                        "рекордер серий: порт вернул ошибку ПОСЛЕ копии кадра, результат подготовки главнее"
                    );
                }
                match staged {
                    Ok(()) => FrameStaging::Staged,
                    Err(error) => FrameStaging::Unreadable(error.to_string()),
                }
            }
            // Форма не совпала: замыкание ничего не готовило, кадр нечитаем.
            (_, Some(problem), _) => FrameStaging::Unreadable(problem),
            // Замыкание не вызывалось и порт сообщил об ошибке.
            (Err(failure), None, None) => FrameStaging::Unreadable(failure.message),
            (Ok(()), None, None) => FrameStaging::Unreadable("порт чтения буфера не вызвал замыкание".to_owned()),
        }
    }

    /// Прибавляет потери камеры перед кадром `sequence` серии. Перед первым кадром — не в счёт: то было
    /// до серии (снимок ещё не начинался).
    fn tally_camera_loss(&mut self, sequence: FrameSequence, loss_before: CameraLossBeforeFrame) {
        if self.window.is_opened_by(sequence) {
            return;
        }
        self.camera_lost_frames = self.camera_lost_frames.saturating_add(loss_before.lost_frames());
    }

    /// Записывает пропуск в журнал. `Err` — писатель не принял событие (серию пора закрывать).
    fn skip(
        &mut self,
        sequence: FrameSequence,
        timestamp: SensorTimestamp,
        reason: SkipReason,
    ) -> Result<(), SeriesTermination> {
        let skipped = SkippedFrame {
            sequence: Some(sequence),
            sensor_timestamp: Some(timestamp),
            reason,
        };
        self.flash.submit_skip(skipped)?;
        self.skipped_frames += 1;
        Ok(())
    }

    /// Хвост шага после кадра: гироскоп, учёт, проверка окончания.
    fn after_frame(&mut self) -> Step {
        if let Step::End(termination) = self.pull_gyro() {
            return Step::End(termination);
        }
        if self.is_complete() {
            return Step::End(SeriesTermination::ReachedRequestedLength);
        }
        Step::Continue
    }

    /// Дочитывает новые показания гироскопа в серию.
    pub(crate) fn pull_gyro(&mut self) -> Step {
        match self.gyro.pull_new_samples(&mut GyroToFlash(&self.flash)) {
            Ok(()) => Step::Continue,
            Err(_) => Step::End(self.flash.stopped_termination()),
        }
    }

    /// Называет потери очереди «ни одного молча» в журнале и проверяет, не набрана ли длина серии.
    pub(crate) fn record_defects(&mut self, defects: Vec<StreamDefect>) -> Step {
        if let Err(termination) = self.name_defects(defects) {
            return Step::End(termination);
        }
        if self.is_complete() {
            return Step::End(SeriesTermination::ReachedRequestedLength);
        }
        Step::Continue
    }

    /// Пишет пропуски очереди в журнал. Брак за границей окна серии в неё не входит: это кадры
    /// следующей серии или хвост после неё.
    fn name_defects(&mut self, defects: Vec<StreamDefect>) -> Result<(), SeriesTermination> {
        for defect in defects {
            if self.window.place_of(defect.sequence, defect.sensor_timestamp) == WindowPlace::Beyond {
                continue;
            }
            // Кадр выпал из очереди, но он кадр серии: дыра камеры перед ним тоже внутри серии.
            self.tally_camera_loss(defect.sequence, defect.camera_loss_before);
            let reason = match defect.reason {
                DefectReason::QueueFull => SkipReason::QueueOverflow,
            };
            self.skip(defect.sequence, defect.sensor_timestamp, reason)?;
            self.accounted_frames += 1;
        }
        Ok(())
    }

    /// Записывает прерывание потока; серия после него всегда заканчивается.
    pub(crate) fn record_interruption(&mut self, interruption: StreamInterruption) -> Step {
        let cause = interruption_cause_of(interruption.cause);
        let recorded = Interruption {
            cause: cause.clone(),
            discarded: interruption.discarded_in_queue as u64,
        };
        match self.flash.submit_interruption(recorded) {
            Ok(()) => Step::End(SeriesTermination::CameraInterrupted { cause }),
            Err(termination) => Step::End(termination),
        }
    }

    /// Закрывает серию: выключает приём, забирает остатки брака и хвост гироскопа, пишет итог.
    pub(crate) fn close(mut self, context: &RecorderContext, mut termination: SeriesTermination) -> LastSeries {
        // Приём — первым делом: камере возвращаются кадры очереди, новые не копятся.
        let stopped = context.lossless.stop_receiving();
        tracing::debug!(
            returned_unused = stopped.returned_unused,
            "рекордер серий: приём выключен"
        );

        // Брак, возникший до выключения приёма, ещё лежит у потребителя: называем его в журнале.
        // Отменённой серии это не нужно, серия с ошибкой записи писать уже не может.
        let defects_are_wanted = matches!(
            termination,
            SeriesTermination::ReachedRequestedLength | SeriesTermination::CameraInterrupted { .. }
        );
        if defects_are_wanted && let Err(failure) = self.name_defects(context.lossless.drain_defects()) {
            termination = failure;
        }
        // Сбой записи главнее: хвост гироскопа писать некуда, закрываемся сразу с причиной сбоя.
        if let Some(failure) = self.flash.failure() {
            termination = failure;
        }
        let gyro_tail = self.wait_gyro_tail(context, &mut termination);

        let end_facts = collect_facts(context);
        let free_space_bytes_after = end_facts.free_space_bytes;
        let losses = context.stream_loss.loss_totals().since(self.losses_at_start);
        // Стадия B дописывает всё отправленное, закрывает писатель и завершается.
        let closed = self.flash.finish(ClosingFacts {
            termination,
            end_facts,
            reader_pool_exhaustions: losses.reader_pool_exhaustions,
            camera_lost_frames: CameraLostFrames::Counted(self.camera_lost_frames),
        });
        self.timings.extend(FramePhase::WriteCell, closed.write_timings);
        self.timings.log_summary(&self.series_id.0);
        if closed.unwritten_after_failure > 0 {
            tracing::warn!(
                series = %self.series_id.0,
                unwritten = closed.unwritten_after_failure,
                "рекордер серий: после сбоя записи подготовленные кадры не записаны и в журнал не попали; \
                 причину называет исход серии"
            );
        }
        let result = match closed.summary {
            Ok(summary) => SeriesResult::Closed(Box::new(summary)),
            Err(message) => {
                tracing::error!(%message, series = %self.series_id.0, "рекордер серий: манифест с итогом не записан");
                SeriesResult::CloseFailed { message }
            }
        };
        LastSeries {
            series_id: self.series_id,
            directory: self.directory,
            result,
            free_space_bytes_after,
            reader_pool_exhaustions: losses.reader_pool_exhaustions,
            camera_lost_frames: CameraLostFrames::Counted(self.camera_lost_frames),
            gyro_tail,
        }
    }

    /// Ждёт запас гироскопа после последнего кадра. Нужен только здоровым закрытиям: после ошибки
    /// записи писатель отравлен, а отмена должна закрыться сразу.
    fn wait_gyro_tail(&mut self, context: &RecorderContext, termination: &mut SeriesTermination) -> GyroTailState {
        if !matches!(
            termination,
            SeriesTermination::ReachedRequestedLength | SeriesTermination::CameraInterrupted { .. }
        ) {
            return GyroTailState::NotWaited;
        }
        let outcome = self.gyro.pull_tail(
            &mut GyroToFlash(&self.flash),
            self.last_timestamp,
            context.config.gyro_margin_after(),
            context.config.wait_tick(),
            context.config.gyro_tail_wait_timeout(),
            || context.shared.is_cancel_requested(),
        );
        match outcome {
            Ok(TailOutcome::Covered) => GyroTailState::Covered,
            Ok(TailOutcome::SensorSilent) => {
                tracing::warn!("рекордер серий: гироскоп не покрыл запас после последнего кадра");
                GyroTailState::SensorSilent
            }
            // Отмена посреди ожидания: хвост не дописан, но «датчик молчит» тут не утверждаем.
            Ok(TailOutcome::CancelledWhileWaiting) => GyroTailState::NotWaited,
            Err(_) => {
                *termination = self.flash.stopped_termination();
                GyroTailState::NotWaited
            }
        }
    }
}
