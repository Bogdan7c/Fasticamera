//! Статус рекордера для плашки на экране, сценария и тестов, и общее состояние, через которое
//! ручка `RecorderHandle` говорит с потоком записи (`Busy`, `cancel`, `status`, `wait_idle`
//! не ждут поток записи: он занят кадрами).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use raw_series::{CameraLostFrames, SeriesId, SeriesSummary};

use crate::request::SeriesTarget;

/// Чем занят рекордер.
#[derive(Debug, Clone, PartialEq)]
pub enum RecorderStatus {
    /// Не пишет. `last` — итог последней серии этого запуска приложения.
    Idle { last: Option<LastSeries> },
    /// Команда принята, ждём первый кадр камеры (по нему становятся известны камера и размер кадра).
    AwaitingFirstFrame,
    /// Серия пишется.
    Recording(RecordingProgress),
}

/// Ход серии для плашки «идёт запись».
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingProgress {
    pub series_id: SeriesId,
    pub frames_written: u64,
    /// Названные пропуски (очередь, чтение, запись).
    pub frames_skipped: u64,
    /// Сколько секунд сцены уже покрыто: метка последнего кадра минус метка первого (время сенсора).
    pub elapsed: Duration,
    pub target: SeriesTarget,
}

/// Итог закрытой серии.
#[derive(Debug, Clone, PartialEq)]
pub struct LastSeries {
    pub series_id: SeriesId,
    /// Каталог серии на накопителе.
    pub directory: PathBuf,
    pub result: SeriesResult,
    /// Свободное место после серии; `None` — узнать не удалось.
    pub free_space_bytes_after: Option<u64>,
    /// Сколько раз за серию reader камеры упёрся в предел пула (кадры не потеряны, а задержаны и записаны).
    /// Число лежит и в счётчиках манифеста серии (`reader_pool_exhaustions`).
    pub reader_pool_exhaustions: u64,
    /// Сколько кадров камера потеряла за серию до потока (дыры в метках сенсора). В журнал серии они не
    /// попадают: у них нет номера потока. Рекордер всегда считает их (`Counted`); тип общий с манифестом,
    /// чтобы показ различал «0» и «не считалось». Лежит и в манифесте (`camera_lost_frames`).
    pub camera_lost_frames: CameraLostFrames,
    pub gyro_tail: GyroTailState,
}

/// Закрыт ли манифест серии.
#[derive(Debug, Clone, PartialEq)]
pub enum SeriesResult {
    /// Манифест записан с исходом (он внутри сводки). Сводка в коробке: с двумя счётчиками потока она
    /// крупная, а `RecorderStatus::Idle` несёт её внутри `LastSeries` — без коробки самый крупный вариант
    /// статуса разросся бы (clippy `large_enum_variant`, тот же приём, что `SeriesSummary::frames_io`).
    Closed(Box<SeriesSummary>),
    /// Манифест с итогом записать не удалось: каталог остался с исходом «в процессе», читатель
    /// назовёт такую серию брошенной. Текст — ошибка записи.
    CloseFailed { message: String },
}

/// Покрыт ли гироскопом запас после последнего кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroTailState {
    /// Часы гироскопа дошли до `последний кадр + запас`.
    Covered,
    /// Датчик не дошёл до нужной метки за отведённое время: у серии дыра в хвосте гироскопа.
    SensorSilent,
    /// Хвост не ждали (отмена, ошибка записи): серия закрыта сразу.
    NotWaited,
}

/// Что сейчас делает рекордер (без итога прошлой серии).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Activity {
    Idle,
    AwaitingFirstFrame,
    Recording(RecordingProgress),
}

struct Inner {
    activity: Activity,
    last: Option<LastSeries>,
}

/// Общее состояние рекордера: ручка и поток записи видят одно и то же.
pub(crate) struct SharedState {
    inner: Mutex<Inner>,
    became_idle: Condvar,
    /// Просьба отменить текущую серию. Читается потоком записи на каждом шаге ожидания.
    cancel_requested: AtomicBool,
}

impl SharedState {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                activity: Activity::Idle,
                last: None,
            }),
            became_idle: Condvar::new(),
            cancel_requested: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Под замком только присваивания значений: после паники в другом потоке состояние цело.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Занимает рекордер под новую серию. `false` — уже занят (ответ `Busy`), состояние не тронуто.
    pub(crate) fn try_claim(&self) -> bool {
        let mut inner = self.lock();
        if inner.activity != Activity::Idle {
            return false;
        }
        inner.activity = Activity::AwaitingFirstFrame;
        self.cancel_requested.store(false, Ordering::SeqCst);
        true
    }

    /// Серия не началась (отказ в `begin`): рекордер свободен, итог прошлой серии цел.
    pub(crate) fn release_without_series(&self) {
        self.set_idle(|_| {});
    }

    /// Серия началась: рекордер пишет.
    pub(crate) fn publish_progress(&self, progress: RecordingProgress) {
        let mut inner = self.lock();
        if inner.activity != Activity::Idle {
            inner.activity = Activity::Recording(progress);
        }
    }

    /// Серия закрыта: рекордер свободен, итог доступен через `status()`.
    pub(crate) fn finish_series(&self, last: LastSeries) {
        self.set_idle(|inner| inner.last = Some(last));
    }

    fn set_idle(&self, update: impl FnOnce(&mut Inner)) {
        let mut inner = self.lock();
        update(&mut inner);
        inner.activity = Activity::Idle;
        self.became_idle.notify_all();
    }

    /// Просит отменить серию. Если рекордер свободен — ничего не делает (отмена не «копится»).
    pub(crate) fn request_cancel(&self) {
        let inner = self.lock();
        if inner.activity != Activity::Idle {
            self.cancel_requested.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn is_cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::SeqCst)
    }

    pub(crate) fn status(&self) -> RecorderStatus {
        let inner = self.lock();
        match &inner.activity {
            Activity::Idle => RecorderStatus::Idle {
                last: inner.last.clone(),
            },
            Activity::AwaitingFirstFrame => RecorderStatus::AwaitingFirstFrame,
            Activity::Recording(progress) => RecorderStatus::Recording(progress.clone()),
        }
    }

    /// Ждёт, пока рекордер освободится. `true` — свободен, `false` — вышло время.
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let inner = self.lock();
        let (inner, _) = self
            .became_idle
            .wait_timeout_while(inner, timeout, |inner| inner.activity != Activity::Idle)
            .unwrap_or_else(PoisonError::into_inner);
        inner.activity == Activity::Idle
    }
}
