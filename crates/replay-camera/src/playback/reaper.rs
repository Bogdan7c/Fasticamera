//! Жнец: кадры, вернувшиеся с несигнальными fence-ами, ждут здесь и только потом идут обратно в пул.
//!
//! Поток один на бэкенд. Он живёт, пока есть кто-то, кто может вернуть ему кадр (бэкенд или кадр у приложения), и
//! ещё сколько нужно его fence-ам, но не дольше `drain_timeout`: буфер, чей fence так и не сигналил, остаётся утёкшим.

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use camera_android::fence_poll::{FencePollReading, read_poll_events};

use super::pool::PooledBuffer;

/// Кадр, ждущий освобождения.
struct Retiring {
    buffer: PooledBuffer,
    fences: Vec<OwnedFd>,
}

/// Сколько кадров у жнеца ещё не в пуле.
#[derive(Default)]
struct InFlight {
    count: Mutex<usize>,
    idle: Condvar,
}

impl InFlight {
    fn add(&self) {
        *self.lock() += 1;
    }

    /// Кадр ушёл от жнеца: в пул или в утёкшие.
    fn done(&self) {
        let mut count = self.lock();
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.idle.notify_all();
        }
    }

    fn lock(&self) -> MutexGuard<'_, usize> {
        // Под замком только счёт: паника другого потока его не портит.
        self.count.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Ручка жнеца. Клоны лежат в каждом кадре, отданном приложению.
#[derive(Clone)]
pub struct Reaper {
    incoming: Sender<Retiring>,
    leaks: Arc<AtomicU64>,
    in_flight: Arc<InFlight>,
}

impl Reaper {
    pub fn spawn(wait_step: Duration, drain_timeout: Duration) -> std::io::Result<Self> {
        let (incoming, receiver) = channel();
        let leaks = Arc::new(AtomicU64::new(0));
        let thread_leaks = Arc::clone(&leaks);
        let in_flight = Arc::new(InFlight::default());
        let thread_in_flight = Arc::clone(&in_flight);
        std::thread::Builder::new()
            .name("replay-reaper".to_owned())
            .spawn(move || run(&receiver, &thread_leaks, &thread_in_flight, wait_step, drain_timeout))?;
        Ok(Self {
            incoming,
            leaks,
            in_flight,
        })
    }

    /// Дожидается, пока все отданные буферы вернутся в пул (их fence просигналят), не дольше `limit`; `false` — не
    /// дождались. Пошаговой подаче: сколько буферов свободно, не должно зависеть от проворства этого потока.
    pub fn wait_idle(&self, limit: Duration) -> bool {
        let count = self.in_flight.lock();
        let (count, _timed_out) = self
            .in_flight
            .idle
            .wait_timeout_while(count, limit, |count| *count > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *count == 0
    }

    /// Сколько буферов оставлено утёкшими: их fence не сигналил.
    pub fn leaked(&self) -> u64 {
        self.leaks.load(Ordering::Relaxed)
    }

    /// Забирает буфер; в пул он вернётся, когда просигналят все `fences`.
    pub fn retire(&self, buffer: PooledBuffer, fences: Vec<OwnedFd>) {
        if fences.is_empty() {
            drop(buffer);
            return;
        }
        self.in_flight.add();
        if let Err(refused) = self.incoming.send(Retiring { buffer, fences }) {
            // Поток жнеца умер (паника): дождаться fence некому, значит буфер писать нельзя.
            tracing::error!("поток освобождения кадров не работает: буфер оставлен утёкшим");
            self.leaks.fetch_add(1, Ordering::Relaxed);
            refused.0.buffer.quarantine();
            self.in_flight.done();
        }
    }
}

fn run(
    receiver: &Receiver<Retiring>,
    leaks: &AtomicU64,
    in_flight: &InFlight,
    wait_step: Duration,
    drain_timeout: Duration,
) {
    let mut waiting: Vec<Retiring> = Vec::new();
    let mut closed_at = None;
    loop {
        if waiting.is_empty() && closed_at.is_none() {
            match receiver.recv() {
                Ok(retiring) => waiting.push(retiring),
                Err(_) => closed_at = Some(Instant::now()),
            }
        }
        loop {
            match receiver.try_recv() {
                Ok(retiring) => waiting.push(retiring),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    closed_at.get_or_insert_with(Instant::now);
                    break;
                }
            }
        }
        sweep(&mut waiting, leaks, in_flight, wait_step);
        if let Some(closed_at) = closed_at {
            if waiting.is_empty() {
                return;
            }
            if closed_at.elapsed() >= drain_timeout {
                for retiring in waiting.drain(..) {
                    leaks.fetch_add(1, Ordering::Relaxed);
                    retiring.buffer.quarantine();
                    in_flight.done();
                }
                tracing::error!("fence кадров не дождались при остановке: буферы оставлены утёкшими");
                return;
            }
        }
    }
}

/// Один проход: ждёт не дольше `wait_step` любого fence и отпускает кадры, у которых сигнальны все.
fn sweep(waiting: &mut Vec<Retiring>, leaks: &AtomicU64, in_flight: &InFlight, wait_step: Duration) {
    if waiting.is_empty() {
        return;
    }
    let mut descriptors: Vec<libc::pollfd> = waiting
        .iter()
        .flat_map(|retiring| &retiring.fences)
        .map(|fence| libc::pollfd {
            fd: fence.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let timeout_ms = i32::try_from(wait_step.as_millis()).unwrap_or(i32::MAX).max(1);
    let count = libc::nfds_t::try_from(descriptors.len()).unwrap_or(libc::nfds_t::MAX);
    // SAFETY: `descriptors` — действительный массив из `count` элементов, дескрипторы живы (ими владеет `waiting`).
    let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), count, timeout_ms) };
    if ready <= 0 {
        return;
    }
    let mut readings = descriptors
        .iter()
        .map(|descriptor| read_poll_events(descriptor.revents));
    let mut index = 0;
    while index < waiting.len() {
        let fence_readings: Vec<FencePollReading> = readings.by_ref().take(waiting[index].fences.len()).collect();
        if fence_readings.contains(&FencePollReading::Failed) {
            // Ошибочный fence не значит «видеокарта дочитала»: буфер не переиспользуется.
            tracing::error!("fence кадра в состоянии ошибки: буфер оставлен утёкшим");
            leaks.fetch_add(1, Ordering::Relaxed);
            waiting.remove(index).buffer.quarantine();
            in_flight.done();
            continue;
        }
        let mut reading = fence_readings.iter();
        waiting[index]
            .fences
            .retain(|_| reading.next() != Some(&FencePollReading::Signaled));
        if waiting[index].fences.is_empty() {
            drop(waiting.remove(index).buffer);
            in_flight.done();
        } else {
            index += 1;
        }
    }
}
