//! Единственный НЕблокирующий вход к `RecorderHandle::begin`: общий для затвора и сценария adb.
//!
//! `begin` ждёт первый кадр камеры (до `first_frame_timeout_ms`), поэтому звать его из потока экрана или
//! маршрутизатора нельзя. Этот рабочий поток принимает заявку, сразу возвращает вызывающему «принято», а дальше
//! сам ведёт серию: `begin` → событие «началась» → ожидание конца → событие «закончилась».
//!
//! # Инварианты
//! * на каждую принятую заявку приходит РОВНО ОДНО конечное событие ([`SeriesEvent::Refused`] или
//!   [`SeriesEvent::Ended`]); перед ним может прийти [`SeriesEvent::Started`];
//! * одновременно живёт одна заявка: пока рабочий не отдал конечное событие, новая заявка получает `Busy`.
//!   Одной проверки `status()` рекордера мало: он остаётся `Idle`, пока рабочий не дошёл до `begin`;
//! * рабочий владеет только ожиданием; сама серия принадлежит рекордеру;
//! * паника внутри задания (слушатель или рекордер) не убивает рабочего и не оставляет заявку «в полёте»:
//!   владелец заявки получает конечное событие, поток живёт для следующих заявок;
//! * заявка, стоящая в канале в момент остановки рабочего или отмены, до `begin` не доходит: она получает
//!   отказ (одно конечное событие), а не начинает новую серию.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use raw_series::SeriesId;
use raw_series_recorder::{BeginOutcome, LastSeries, RecorderHandle, RecorderStatus, SeriesRequest, UnavailableReason};

/// Имя рабочего потока.
const WORKER_THREAD_NAME: &str = "fasticamera-series-begin";
/// Шаг ожидания конца серии: через него рабочий замечает просьбу остановиться.
const IDLE_WAIT_SLICE: Duration = Duration::from_millis(250);

/// Что приложению нужно от рекордера. Трейт — шов для тестов сервиса: настоящий рекордер или подставной.
pub trait SeriesRecorderPort: Send + Sync {
    /// Блокирует до первого кадра (см. `RecorderHandle::begin`).
    fn begin(&self, request: SeriesRequest) -> BeginOutcome;
    fn status(&self) -> RecorderStatus;
    /// `true` — рекордер свободен, `false` — вышло время.
    fn wait_idle(&self, timeout: Duration) -> bool;
    fn cancel(&self);
}

impl SeriesRecorderPort for RecorderHandle {
    fn begin(&self, request: SeriesRequest) -> BeginOutcome {
        RecorderHandle::begin(self, request)
    }

    fn status(&self) -> RecorderStatus {
        RecorderHandle::status(self)
    }

    fn wait_idle(&self, timeout: Duration) -> bool {
        RecorderHandle::wait_idle(self, timeout)
    }

    fn cancel(&self) {
        RecorderHandle::cancel(self);
    }
}

/// Чем закончилась серия, начатая через рабочего.
#[derive(Debug, Clone, PartialEq)]
pub enum SeriesEnd {
    /// Рекордер закрыл серию; итог внутри.
    Closed(Box<LastSeries>),
    /// Рекордер освободился, но итога именно этой серии в статусе нет (серию успел сменить другой вход).
    ResultMissing { series_id: SeriesId },
}

/// События заявки.
#[derive(Debug, Clone, PartialEq)]
pub enum SeriesEvent {
    /// Серия идёт: первый кадр получен, каталог создан.
    Started(SeriesId),
    /// Серию начать не удалось (конечное событие). Внутри — не `Started`.
    Refused(BeginOutcome),
    /// Серия закончилась (конечное событие).
    Ended(SeriesEnd),
}

/// Кто получает события заявки. Вызывается из рабочего потока: не блокировать надолго.
pub type SeriesListener = Box<dyn FnMut(SeriesEvent) + Send>;

/// Почему заявка не принята (рабочий её не видел).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitRefusal {
    /// Рекордер занят: идёт чужая серия или предыдущая заявка ещё не закрыта.
    Busy,
    /// Рабочий остановлен.
    WorkerStopped,
}

struct Job {
    request: SeriesRequest,
    listener: SeriesListener,
    /// Отмена, снятая со счётчика поколений в момент постановки заявки.
    cancel: CancelProbe,
}

/// Проверка «заявку отменили, пока она стояла или шла»: счётчик поколений общий с [`BeginWorker`], а число
/// запоминается при постановке. Отмена увеличивает счётчик, и все заявки, поставленные до неё, считаются
/// отменёнными; заявки, поставленные после, не затронуты.
#[derive(Clone)]
struct CancelProbe {
    generation: Arc<AtomicU64>,
    submitted_at: u64,
}

impl CancelProbe {
    fn is_cancelled(&self) -> bool {
        self.generation.load(Ordering::SeqCst) != self.submitted_at
    }
}

/// Снимает флаг «заявка в полёте» при выходе из области видимости, в том числе при панике.
struct InFlightGuard(Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Что рабочему нужно знать о внешнем мире, пока он ведёт заявку.
struct JobContext<'a> {
    recorder: &'a dyn SeriesRecorderPort,
    stop_requested: &'a AtomicBool,
}

/// Рабочий поток начала серий.
pub struct BeginWorker {
    recorder: Arc<dyn SeriesRecorderPort>,
    jobs: Mutex<Option<Sender<Job>>>,
    /// Заявка принята и ещё не дошла до конечного события.
    job_in_flight: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
    /// Счётчик отмен: см. [`CancelProbe`].
    cancel_generation: Arc<AtomicU64>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl BeginWorker {
    /// Запускает рабочего. Ошибка — не создался поток (громко: без него записи нет).
    pub fn start(recorder: Arc<dyn SeriesRecorderPort>) -> std::io::Result<Self> {
        let (sender, receiver) = channel::<Job>();
        let job_in_flight = Arc::new(AtomicBool::new(false));
        let stop_requested = Arc::new(AtomicBool::new(false));
        let thread_recorder = Arc::clone(&recorder);
        let thread_in_flight = Arc::clone(&job_in_flight);
        let thread_stop = Arc::clone(&stop_requested);
        let cancel_generation = Arc::new(AtomicU64::new(0));
        let thread = std::thread::Builder::new()
            .name(WORKER_THREAD_NAME.to_owned())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    // Флаг снимется при любом выходе из итерации, даже если `run_job` сам упадёт.
                    let _in_flight = InFlightGuard(Arc::clone(&thread_in_flight));
                    let context = JobContext {
                        recorder: &*thread_recorder,
                        stop_requested: &thread_stop,
                    };
                    run_job(&context, job);
                }
            })?;
        Ok(Self {
            recorder,
            jobs: Mutex::new(Some(sender)),
            job_in_flight,
            stop_requested,
            cancel_generation,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Ставит заявку и сразу возвращается. `Ok` — события придут в `listener` (одно конечное обязательно).
    /// `Err` — `listener` НЕ вызывался и не будет, состояние рекордера не тронуто.
    pub fn try_submit(&self, request: SeriesRequest, listener: SeriesListener) -> Result<(), SubmitRefusal> {
        // Заявку занимаем одним атомарным шагом: два быстрых нажатия не пройдут оба.
        if self
            .job_in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(SubmitRefusal::Busy);
        }
        // Чужая серия (сценарий, начатый мимо этого входа) тоже занимает рекордер.
        if !matches!(self.recorder.status(), RecorderStatus::Idle { .. }) {
            self.job_in_flight.store(false, Ordering::SeqCst);
            return Err(SubmitRefusal::Busy);
        }
        let sent = {
            let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            let cancel = CancelProbe {
                generation: Arc::clone(&self.cancel_generation),
                submitted_at: self.cancel_generation.load(Ordering::SeqCst),
            };
            jobs.as_ref().map(|sender| {
                sender.send(Job {
                    request,
                    listener,
                    cancel,
                })
            })
        };
        match sent {
            Some(Ok(())) => Ok(()),
            Some(Err(_)) | None => {
                self.job_in_flight.store(false, Ordering::SeqCst);
                Err(SubmitRefusal::WorkerStopped)
            }
        }
    }

    /// Отменяет принятую заявку, где бы она ни была: стоит в очереди (до `begin` не дойдёт, получит отказ
    /// `Cancelled`), ждёт первый кадр или уже ведёт серию (серия закроется исходом «отменена»).
    /// Без заявки в полёте не делает ничего: чужую серию (которую не вело это окно) не трогает.
    pub fn cancel_in_flight(&self) {
        if !self.job_in_flight.load(Ordering::SeqCst) {
            return;
        }
        // Сначала помечаем заявку, потом просим рекордер: так заявка не проскочит в окно между ними.
        self.cancel_generation.fetch_add(1, Ordering::SeqCst);
        self.recorder.cancel();
    }

    /// Занят ли вход заявкой (для плашки и тестов).
    pub fn has_job_in_flight(&self) -> bool {
        self.job_in_flight.load(Ordering::SeqCst)
    }
}

/// Что уже случилось с заявкой (нужно, чтобы после паники отдать ровно одно конечное событие).
#[derive(Default)]
struct JobProgress {
    /// Номер серии, если `Started` уже отправлен.
    started: Option<SeriesId>,
    /// Конечное событие уже передано (или передаётся) слушателю.
    terminal_delivered: bool,
}

/// Отправляет событие слушателю и помечает, было ли оно конечным.
fn emit(listener: &mut SeriesListener, progress: &mut JobProgress, event: SeriesEvent) {
    if matches!(event, SeriesEvent::Refused(_) | SeriesEvent::Ended(_)) {
        // Ставим отметку ДО вызова: если слушатель упадёт на конечном событии, второго не будет.
        progress.terminal_delivered = true;
    }
    listener(event);
}

/// Одна заявка под защитой от паники: любой исход заканчивается РОВНО ОДНИМ конечным событием.
fn run_job(context: &JobContext<'_>, job: Job) {
    let Job {
        request,
        mut listener,
        cancel,
    } = job;
    let mut progress = JobProgress::default();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        drive_series(context, &cancel, request, &mut listener, &mut progress);
    }));
    if let Err(payload) = outcome {
        tracing::error!(
            target: "fasticamera::series",
            panic = %panic_message(&*payload),
            "паника в задании рабочего начала серий; заявка закрывается отказом"
        );
        settle_after_panic(context, &mut listener, &mut progress);
    }
}

/// После паники: идущую серию отменяем (чтобы не осталась без хозяина) и отдаём недостающее конечное событие.
fn settle_after_panic(context: &JobContext<'_>, listener: &mut SeriesListener, progress: &mut JobProgress) {
    if progress.terminal_delivered {
        return;
    }
    let terminal = match progress.started.clone() {
        Some(series_id) => {
            guarded("отмена серии после паники", || {
                context.recorder.cancel()
            });
            SeriesEvent::Ended(SeriesEnd::ResultMissing { series_id })
        }
        None => SeriesEvent::Refused(BeginOutcome::Unavailable(UnavailableReason::RecorderStopped)),
    };
    guarded("конечное событие после паники", || {
        emit(listener, progress, terminal)
    });
}

/// Выполняет действие, не давая панике выйти наружу; паника попадает в журнал.
fn guarded(what: &str, action: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(action)) {
        tracing::error!(
            target: "fasticamera::series",
            panic = %panic_message(&*payload),
            "повторная паника: {what}"
        );
    }
}

/// Текст паники для журнала (панику с не-строковой нагрузкой называем так).
fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "нагрузка паники не текст".to_owned())
}

/// Отказ ещё до `begin`: рабочего останавливают или заявку отменили, пока она стояла в канале.
fn refusal_before_begin(context: &JobContext<'_>, cancel: &CancelProbe) -> Option<BeginOutcome> {
    if context.stop_requested.load(Ordering::SeqCst) {
        Some(BeginOutcome::Unavailable(UnavailableReason::RecorderStopped))
    } else if cancel.is_cancelled() {
        Some(BeginOutcome::Unavailable(UnavailableReason::Cancelled))
    } else {
        None
    }
}

/// Тело заявки: `begin`, событие «началась», ожидание конца, событие «закончилась».
fn drive_series(
    context: &JobContext<'_>,
    cancel: &CancelProbe,
    request: SeriesRequest,
    listener: &mut SeriesListener,
    progress: &mut JobProgress,
) {
    if let Some(refusal) = refusal_before_begin(context, cancel) {
        emit(listener, progress, SeriesEvent::Refused(refusal));
        return;
    }
    let series_id = match context.recorder.begin(request) {
        BeginOutcome::Started(series_id) => series_id,
        refusal => {
            emit(listener, progress, SeriesEvent::Refused(refusal));
            return;
        }
    };
    progress.started = Some(series_id.clone());
    emit(listener, progress, SeriesEvent::Started(series_id.clone()));
    let mut cancel_sent = false;
    loop {
        // Просьба остановиться или отмена заявки: серию закрываем один раз, дальше ждём её конца.
        if (context.stop_requested.load(Ordering::SeqCst) || cancel.is_cancelled()) && !cancel_sent {
            context.recorder.cancel();
            cancel_sent = true;
        }
        if context.recorder.wait_idle(IDLE_WAIT_SLICE) {
            break;
        }
    }
    let end = match context.recorder.status() {
        RecorderStatus::Idle { last: Some(last) } if last.series_id == series_id => SeriesEnd::Closed(Box::new(last)),
        other => {
            tracing::warn!(
                target: "fasticamera::series",
                series = %series_id.0,
                ?other,
                "рекордер свободен, но итога этой серии в статусе нет"
            );
            SeriesEnd::ResultMissing { series_id }
        }
    };
    emit(listener, progress, SeriesEvent::Ended(end));
}

impl Drop for BeginWorker {
    fn drop(&mut self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        // Закрываем канал: рабочий выйдет после текущей заявки (идущую серию он сам отменит, а стоящие в
        // канале заявки получат отказ: флаг остановки выставлен до закрытия).
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner).take();
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(thread) = thread
            && thread.join().is_err()
        {
            tracing::error!(target: "fasticamera::series", "рабочий начала серий завершился паникой");
        }
    }
}

#[cfg(test)]
#[path = "begin_worker_tests.rs"]
mod tests;
