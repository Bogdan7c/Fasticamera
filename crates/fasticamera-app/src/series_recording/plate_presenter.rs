//! Показ плашки статуса записи: раз в период читает рекордер и обновляет плашку оператора.
//!
//! Живёт в СВОЁМ потоке, а не в кадровом тике экрана: во время сценариев экран камеры снят (его кадры не идут), а
//! запись и плашка должны жить. Поток спит `refresh_interval_ms` (5 Гц по умолчанию); отправка платформе идёт только
//! при смене текста (это решает [`PlateOwnership::present`]), так что реальных команд намного меньше пяти в секунду.
//!
//! Решение «что показывать» вынесено в [`PlatePresenter::present_once`]: тест вызывает его с заданным временем,
//! без потока и сна.
//!
//! Когда плашка видна: во время серии — всегда; причина отказа — `refusal_hold_ms`; в простое (после запуска или
//! конца серии) — `idle_display_ms`, потом плашка убирается: она внизу и перекрывает кнопки экрана.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use raw_series_recorder::FreeSpacePort;
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptService};

use super::begin_worker::SeriesRecorderPort;
use super::config::PlateConfig;
use super::plate::{plate_for, refusal_plate};
use super::prompts::{PlateOwnership, Presentation};

/// Имя потока плашки.
const PRESENTER_THREAD_NAME: &str = "fasticamera-rec-plate";

/// Причина отказа, которую плашка держит ограниченное время.
#[derive(Default)]
pub struct RefusalNotes {
    latest: Mutex<Option<(Instant, OperatorPrompt)>>,
}

impl RefusalNotes {
    /// Запоминает плашку отказа (её показывают `refusal_hold_ms`, потом возвращается обычный статус).
    pub fn note(&self, at: Instant, prompt: OperatorPrompt) {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some((at, prompt));
    }

    /// Отказ, который ещё надо показывать на момент `now`.
    pub(super) fn current(&self, now: Instant, hold: Duration) -> Option<OperatorPrompt> {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest
            .as_ref()
            .filter(|(at, _)| now.saturating_duration_since(*at) < hold)
            .map(|(_, prompt)| prompt.clone())
    }

    /// Забывает отказ (началась новая серия: статус важнее прошлой причины).
    pub fn forget(&self) {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Что нужно презентеру.
pub struct PresenterParts {
    pub recorder: Arc<dyn SeriesRecorderPort>,
    pub free_space: Arc<dyn FreeSpacePort>,
    /// Каталог серий: по нему меряется свободное место.
    pub series_root: PathBuf,
    /// Платформенный сервис плашки (мимо обёртки: это наши показы).
    pub prompts: Arc<dyn OperatorPromptService>,
    pub ownership: Arc<PlateOwnership>,
    pub refusals: Arc<RefusalNotes>,
    pub config: PlateConfig,
}

/// Презентер плашки; поток останавливается при уничтожении.
pub struct PlatePresenter {
    core: Arc<PresenterCore>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

struct PresenterCore {
    parts: PresenterParts,
    /// С какого момента рекордер в простое (первое наблюдение простоя после запуска или после серии);
    /// `None` — идёт серия.
    idle_since: Mutex<Option<Instant>>,
}

impl PresenterCore {
    fn present_once(&self, now: Instant) -> Presentation {
        let parts = &self.parts;
        let hold = Duration::from_millis(u64::from(parts.config.refusal_hold_ms));
        let status = parts.recorder.status();
        let busy = !matches!(status, raw_series_recorder::RecorderStatus::Idle { .. });
        let idle_for = self.note_idle(busy, now);
        // Идущая серия важнее прошлого отказа; в простое отказ держится `hold`.
        if !busy && let Some(refusal) = parts.refusals.current(now, hold) {
            return parts.ownership.present(&refusal, &*parts.prompts);
        }
        let idle_display = Duration::from_millis(u64::from(parts.config.idle_display_ms));
        if idle_for.is_some_and(|idle| idle >= idle_display) {
            return parts.ownership.withdraw(&*parts.prompts);
        }
        let free = parts.free_space.free_bytes(&parts.series_root).ok();
        parts.ownership.present(&plate_for(&status, free), &*parts.prompts)
    }

    /// Отмечает простой и возвращает, сколько он длится (`None` — идёт серия).
    fn note_idle(&self, busy: bool, now: Instant) -> Option<Duration> {
        let mut idle_since = self.idle_since.lock().unwrap_or_else(PoisonError::into_inner);
        if busy {
            *idle_since = None;
            return None;
        }
        let since = *idle_since.get_or_insert(now);
        Some(now.saturating_duration_since(since))
    }
}

impl PlatePresenter {
    /// Запускает поток плашки.
    pub fn start(parts: PresenterParts) -> std::io::Result<Self> {
        let period = Duration::from_millis(u64::from(parts.config.refresh_interval_ms.max(1)));
        let core = Arc::new(PresenterCore {
            parts,
            idle_since: Mutex::new(None),
        });
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_core = Arc::clone(&core);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name(PRESENTER_THREAD_NAME.to_owned())
            .spawn(move || {
                let (flag, wake) = &*thread_stop;
                loop {
                    thread_core.present_once(Instant::now());
                    let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, period, |stopped| !*stopped)
                        .unwrap_or_else(PoisonError::into_inner);
                    if *stopped {
                        return;
                    }
                }
            })?;
        Ok(Self {
            core,
            stop,
            thread: Some(thread),
        })
    }

    /// Один шаг показа (тесты и немедленное обновление после события).
    pub fn present_once(&self, now: Instant) -> Presentation {
        self.core.present_once(now)
    }
}

impl Drop for PlatePresenter {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!(target: "fasticamera::series", "поток плашки записи завершился паникой");
        }
    }
}

/// Плашка отказа для заметки (общий конструктор: сервис затвора и сценарий).
pub fn note_refusal(notes: &RefusalNotes, now: Instant, outcome: &raw_series_recorder::BeginOutcome) {
    notes.note(now, refusal_plate(outcome));
}

#[cfg(test)]
#[path = "plate_presenter_tests.rs"]
mod tests;
