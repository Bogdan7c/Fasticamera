//! Потоки чтения: кадр из файлов сцены — сразу в буфер пула, с проверкой суммы.
//!
//! Потоки берут задания из общей очереди и читают одновременно (`FrameBytes` читает «с места», без общего курсора).
//! Порядок кадров держит не читатель, а очередь ожидающих у подачи. Брошенное задание (позиция ушла, сессия
//! остановлена) не читается: остановка ждёт не дольше уже идущего чтения.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use raw_series::scene::{FrameBytes, RawResultBlob};

use super::pool::PooledBuffer;

/// Прочитанный кадр.
pub(super) struct ReadyFrame {
    pub(super) buffer: PooledBuffer,
    /// Полный ответ камеры, если сцена его писала и он цел.
    pub(super) raw_result: Option<Vec<u8>>,
}

/// Кадр не прочитался. Буфер уже вернулся в пул.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReadFailure {
    pub(super) reason: String,
}

pub(super) type ReadOutcome = Result<ReadyFrame, ReadFailure>;

struct Job {
    bytes: FrameBytes,
    raw_result: Option<RawResultBlob>,
    buffer: PooledBuffer,
    reply: SyncSender<ReadOutcome>,
    abandoned: Arc<AtomicBool>,
}

/// Заказанное чтение. Сброс отменяет задание, до которого потоки ещё не дошли.
pub(super) struct PendingRead {
    outcome: Receiver<ReadOutcome>,
    abandoned: Arc<AtomicBool>,
}

impl PendingRead {
    pub(super) fn recv_timeout(&self, wait: Duration) -> Result<ReadOutcome, RecvTimeoutError> {
        self.outcome.recv_timeout(wait)
    }

    /// Дожидается чтения по-настоящему, сколько бы оно ни шло.
    pub(super) fn wait(&self) -> ReadOutcome {
        self.outcome.recv().unwrap_or_else(|_| {
            Err(ReadFailure {
                reason: "поток чтения оборвался".to_owned(),
            })
        })
    }
}

impl Drop for PendingRead {
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::Release);
    }
}

/// Потоки чтения одного бэкенда.
pub(super) struct Readers {
    jobs: Option<Sender<Job>>,
    threads: Vec<JoinHandle<()>>,
}

impl Readers {
    /// `count` потоков чтения; `delay` — искусственное замедление каждого кадра (проверка детерминизма), обычно ноль.
    pub(super) fn spawn(count: usize, delay: Duration) -> std::io::Result<Self> {
        let (jobs, receiver) = channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        let threads = (0..count.max(1))
            .map(|index| {
                let receiver = Arc::clone(&receiver);
                std::thread::Builder::new()
                    .name(format!("replay-reader-{index}"))
                    .spawn(move || work(&receiver, delay))
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        Ok(Self {
            jobs: Some(jobs),
            threads,
        })
    }

    /// Читать кадр в `buffer`; ответ придёт в возвращённое задание.
    pub(super) fn read(
        &self,
        bytes: FrameBytes,
        raw_result: Option<RawResultBlob>,
        buffer: PooledBuffer,
    ) -> PendingRead {
        let (reply, outcome) = sync_channel(1);
        let abandoned = Arc::new(AtomicBool::new(false));
        let job = Job {
            bytes,
            raw_result,
            buffer,
            reply,
            abandoned: Arc::clone(&abandoned),
        };
        // Отказ отправки сбрасывает задание вместе с отправителем ответа: ждущий увидит закрытый приёмник.
        if self.jobs.as_ref().is_none_or(|jobs| jobs.send(job).is_err()) {
            tracing::error!("потоки чтения кадров не работают");
        }
        PendingRead { outcome, abandoned }
    }
}

impl Drop for Readers {
    fn drop(&mut self) {
        self.jobs = None;
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                tracing::error!("поток чтения кадров завершился паникой");
            }
        }
    }
}

fn work(receiver: &Mutex<Receiver<Job>>, delay: Duration) {
    loop {
        // Замок держится только на время выдачи задания, читают потоки параллельно.
        let job = receiver.lock().unwrap_or_else(PoisonError::into_inner).recv();
        let Ok(job) = job else { return };
        let Job {
            bytes,
            raw_result,
            mut buffer,
            reply,
            abandoned,
        } = job;
        if abandoned.load(Ordering::Acquire) {
            // Буфер вернётся в пул сбросом задания.
            continue;
        }
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let outcome =
            fill(&bytes, raw_result.as_ref(), &mut buffer).map(|raw_result| ReadyFrame { buffer, raw_result });
        // Получателя уже нет (позиция ушла вперёд или поток сменился): буфер вернётся в пул сбросом ответа.
        drop(reply.send(outcome));
    }
}

/// Байты кадра и капля ответа; ошибка капли кадр не отменяет, но названа.
fn fill(
    bytes: &FrameBytes,
    raw_result: Option<&RawResultBlob>,
    buffer: &mut PooledBuffer,
) -> Result<Option<Vec<u8>>, ReadFailure> {
    bytes.read_into(buffer.bytes_mut()).map_err(|error| ReadFailure {
        reason: error.to_string(),
    })?;
    buffer.commit().map_err(|error| ReadFailure {
        reason: error.to_string(),
    })?;
    Ok(raw_result.and_then(|blob| match blob.read() {
        Ok(blob) => Some(blob),
        Err(error) => {
            tracing::warn!(%error, "полный ответ камеры в сцене не читается: кадр идёт без него");
            None
        }
    }))
}
