//! Поток записи `fasticamera-raw-series`: принимает команды и ведёт серию от первого кадра до итога.
//!
//! Поток (стадия A конвейера) владеет потребителем очереди и портом чтения буфера; писателем серии
//! владеет стадия B ([`crate::flash_stage`]), которую поток запускает при `begin`. Наружу он говорит только через [`SharedState`] (статус, отмена) и ответ на `begin`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use raw_frame_stream::{LosslessFrames, LosslessPoll};
use raw_series::{InterruptionCause, RecordingEnvironment, SeriesTermination};
use shell_contract::motion::MotionRing;
use shell_contract::thermal::ThermalSource;

use crate::begin::{BegunSeries, prepare_series};
use crate::config::RecorderConfig;
use crate::lease_guard::LeaseGuard;
use crate::ports::{FrameBytesPort, FramesStoragePort, FreeSpacePort, StreamLossPort, WallClockPort};
use crate::request::{BeginOutcome, SeriesRequest};
use crate::series::{RecordingSeries, Step};
use crate::status::SharedState;

/// Команда потоку записи.
pub(crate) enum Command {
    Begin {
        request: SeriesRequest,
        reply: Sender<BeginOutcome>,
    },
    Shutdown,
}

/// Всё, чем владеет поток записи.
pub(crate) struct RecorderContext {
    pub(crate) lossless: LosslessFrames,
    pub(crate) series_root: PathBuf,
    pub(crate) config: RecorderConfig,
    pub(crate) environment: RecordingEnvironment,
    pub(crate) frame_bytes: Box<dyn FrameBytesPort>,
    pub(crate) free_space: Arc<dyn FreeSpacePort>,
    pub(crate) wall_clock: Arc<dyn WallClockPort>,
    pub(crate) stream_loss: Arc<dyn StreamLossPort>,
    pub(crate) frames_storage: Arc<dyn FramesStoragePort>,
    pub(crate) motion: Arc<MotionRing>,
    pub(crate) thermal: Arc<dyn ThermalSource>,
    pub(crate) shared: Arc<SharedState>,
}

/// Главный цикл потока: ждёт команды, пока ручку не уничтожат.
pub(crate) fn run(context: RecorderContext, commands: Receiver<Command>) {
    while let Ok(command) = commands.recv() {
        match command {
            Command::Shutdown => break,
            Command::Begin { request, reply } => run_one_series(&context, &request, reply),
        }
    }
}

/// Одна серия под страховкой: паника вне записи кадра не должна оставить рекордер «занятым».
fn run_one_series(context: &RecorderContext, request: &SeriesRequest, reply: Sender<BeginOutcome>) {
    let outcome = catch_unwind(AssertUnwindSafe(|| begin_and_record(context, request, &reply)));
    if outcome.is_err() {
        tracing::error!("рекордер серий: паника в потоке записи, серия брошена, рекордер освобождён");
        // Ответ `begin` мог не уйти: его отправитель умирает вместе с кадром стека, и ручка
        // получит «рекордер остановлен».
        context.lossless.stop_receiving();
        context.shared.release_without_series();
    }
}

fn begin_and_record(context: &RecorderContext, request: &SeriesRequest, reply: &Sender<BeginOutcome>) {
    match prepare_series(context, request) {
        Err(refusal) => {
            context.shared.release_without_series();
            send_reply(reply, refusal);
        }
        Ok(BegunSeries {
            mut series,
            first_frame,
        }) => {
            context.shared.publish_progress(series.progress());
            send_reply(reply, BeginOutcome::Started(series.series_id.clone()));
            let termination = record_series(context, &mut series, first_frame);
            let last_series = series.close(context, termination);
            context.shared.finish_series(last_series);
        }
    }
}

fn send_reply(reply: &Sender<BeginOutcome>, outcome: BeginOutcome) {
    if reply.send(outcome).is_err() {
        // Вызывающий перестал ждать (ручку уничтожили). Серия идёт дальше сама и закроется отменой.
        tracing::warn!("рекордер серий: ответ на begin некому получить");
    }
}

/// Один кадр под защитой от паники записи: страж вернёт кадр камере при развороте стека.
fn process_frame_guarded(context: &RecorderContext, series: &mut RecordingSeries, guard: LeaseGuard) -> Step {
    match catch_unwind(AssertUnwindSafe(|| series.process_frame(context, guard))) {
        Ok(step) => step,
        Err(_) => {
            tracing::error!("рекордер серий: паника при записи кадра, серия закрывается как ошибка записи");
            Step::End(SeriesTermination::WriteFailed {
                message: "паника при записи кадра".to_owned(),
            })
        }
    }
}

/// Ведёт серию до причины закрытия. Закрытие (`close`) — на вызывающем.
fn record_series(
    context: &RecorderContext,
    series: &mut RecordingSeries,
    first_frame: LeaseGuard,
) -> SeriesTermination {
    // Первому кадру тоже нужна ячейка; не дождались (отмена, сбой флеша) — страж вернёт кадр камере.
    let mut step = match series.await_free_cell(context) {
        Step::Continue => process_frame_guarded(context, series, first_frame),
        end => end,
    };
    let mut last_activity = Instant::now();
    loop {
        // Плашка видит ход серии после каждого шага, в том числе последнего (хвост закрытия долгий).
        context.shared.publish_progress(series.progress());
        if let Step::End(termination) = step {
            return termination;
        }
        if context.shared.is_cancel_requested() {
            return SeriesTermination::Cancelled;
        }
        // Ячейку берём ДО ожидания кадра: пока флеш занят, кадры копятся в очереди (и при её
        // переполнении становятся названными пропусками), а лизинг в руках не висит.
        let waiting_for_cell_since = Instant::now();
        step = series.await_free_cell(context);
        if waiting_for_cell_since.elapsed() >= context.config.wait_tick() {
            // Это не молчание камеры: кадры ждут в очереди, пока освободится ячейка.
            last_activity = Instant::now();
        }
        if step != Step::Continue {
            continue;
        }
        // Потери очереди называем до следующего кадра: журнал идёт в порядке наступления.
        step = series.record_defects(context.lossless.drain_defects());
        if step != Step::Continue {
            continue;
        }
        step = match context.lossless.wait_next(context.config.wait_tick()) {
            LosslessPoll::Frame(lease) => {
                last_activity = Instant::now();
                process_frame_guarded(context, series, LeaseGuard::new(lease))
            }
            LosslessPoll::Interrupted(interruption) => series.record_interruption(interruption),
            LosslessPoll::TimedOut => {
                // Пустое ожидание — повод дочитать гироскоп, а потом проверить, не встала ли камера.
                match series.pull_gyro() {
                    Step::Continue if last_activity.elapsed() >= context.config.frame_stall_timeout() => {
                        Step::End(SeriesTermination::CameraInterrupted {
                            cause: InterruptionCause::Other {
                                message: format!(
                                    "кадры не приходили {} мс подряд, поток не сообщил о прерывании",
                                    context.config.frame_stall_timeout_ms
                                ),
                            },
                        })
                    }
                    other => other,
                }
            }
            LosslessPoll::NotReceiving => Step::End(SeriesTermination::WriteFailed {
                message: "приём кадров выключен посреди серии".to_owned(),
            }),
        };
    }
}
