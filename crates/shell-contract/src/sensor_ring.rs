//! Кольцо отсчётов датчика с курсорами читателей и явным отчётом о потере.
//!
//! Зачем (сцена, `flight-recorder` sim-04, FR76, E80): писатель сцены обязан получить КАЖДЫЙ отсчёт
//! датчика ровно один раз, а если кольцо перезаписало отсчёты раньше, чем их забрали, — узнать об
//! этом явно: сколько отсчётов потеряно и между какими метками времени. Старое чтение гироскопа
//! («выборка за интервал», [`SampleRing::samples_between`]) этого не умеет: оно не помнит, что уже
//! отдано, и о вытеснении молчит.
//!
//! Окно по времени без курсора ([`SampleRing::read_window`]) вытеснение не прячет: вместе с отсчётами оно говорит, цело ли
//! его начало ([`WindowStart`]) — по этому признаку потребитель знает, что получил урезанное окно.
//!
//! Устройство:
//! * [`SampleRing`] — кольцо с ОДНИМ писателем (поток датчика) и многими читателями. Каждому
//!   принятому отсчёту присваивается сквозной порядковый номер (0, 1, 2 …). Номер самого старого
//!   отсчёта в кольце — `stored − len`, отдельно его хранить не нужно;
//! * [`RingReader`] — читатель: помнит номер следующего отсчёта, который ему ещё не отдавали.
//!   Читатели независимы: чтение одного не двигает других;
//! * потеря — это когда номер читателя меньше номера самого старого отсчёта в кольце. Тогда пачка
//!   начинается с самого старого оставшегося отсчёта и несёт [`SampleLoss`] с числом пропавших и
//!   метками по краям пропуска. Пачка и отчёт читаются под одним замком кольца, поэтому согласованы.
//!
//! Отсчёты с не-числом (`NaN`/`±∞` — сбой датчика) и с меткой не позже последней в кольцо не
//! попадают и номера не получают: они считаются в [`RingStats`], а читателю потерей не выглядят
//! (их в кольце никогда не было).

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;

use crate::clock::BoottimeNanos;

/// Отсчёт, который можно хранить в [`SampleRing`]: знает свою метку и умеет проверить себя на не-число.
pub trait RingSample: Copy + Send + 'static {
    /// Метка времени датчика (`CLOCK_BOOTTIME`).
    fn time(&self) -> BoottimeNanos;

    /// Все числовые компоненты отсчёта конечны (не `NaN` и не `±∞`).
    fn is_finite(&self) -> bool;
}

/// Что стало с отсчётом при записи в кольцо.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingPushOutcome {
    Stored,
    /// Записано, самое старое вытеснено (кольцо полно — штатный режим).
    StoredEvictingOldest,
    /// Отвергнуто: метка не позже последней. Кольцо держит строгий порядок времени,
    /// иначе выборка по интервалу была бы неверной.
    RejectedOutOfOrder,
    /// Отвергнуто: компонента отсчёта не число (сбой датчика). В кольцо не попадает, считается в статистике.
    RejectedNonFinite,
}

/// Счётчики кольца с начала его жизни.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RingStats {
    /// Принято в кольцо (каждому принятому — свой порядковый номер).
    pub stored: u64,
    /// Вытеснено переполнением (старые отсчёты, которые читатель мог не успеть забрать).
    pub evicted: u64,
    pub rejected_out_of_order: u64,
    /// Отброшено из-за не-числа в отсчёте.
    pub rejected_non_finite: u64,
}

/// Потеря отсчётов у читателя: кольцо вытеснило их раньше, чем читатель дошёл.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SampleLoss {
    /// Сколько отсчётов пропало.
    pub lost_samples: u64,
    /// Метка последнего отсчёта, который читатель получил до пропуска; `None` — читатель ещё ничего не получал.
    pub after: Option<BoottimeNanos>,
    /// Метка первого отсчёта, который читатель получил после пропуска (самый старый из оставшихся в кольце).
    pub before: BoottimeNanos,
}

/// Окно отсчётов, прочитанное одним взглядом на кольцо ([`SampleRing::read_window`]): сами отсчёты и признак, что
/// начало окна уже вытеснено из кольца и читатель получил его урезанным.
#[derive(Debug, Clone, PartialEq)]
pub struct RingWindow<S> {
    /// Отсчёты окна по возрастанию времени (то же, что вернул бы [`SampleRing::samples_between`]).
    pub samples: Vec<S>,
    /// Цело ли начало окна.
    pub start: WindowStart,
}

/// Цело ли начало запрошенного окна: вытеснение кольца могло съесть его начало молча.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowStart {
    /// Ни один отсчёт, который попал бы в окно, не вытеснен.
    Intact,
    /// Кольцо вытеснило отсчёты с меткой не раньше начала окна: окно короче, чем должно быть.
    Evicted,
}

#[derive(Debug)]
struct RingState<S> {
    samples: VecDeque<S>,
    capacity: NonZeroUsize,
    stats: RingStats,
    /// Метка последнего вытесненного отсчёта (самого свежего из потерянных). Вытесняется всегда самый старый, поэтому
    /// все вытесненные отсчёты не позже этой метки; `None` — вытеснений не было.
    last_evicted_time: Option<BoottimeNanos>,
}

impl<S: RingSample> RingState<S> {
    /// Порядковый номер самого старого отсчёта в кольце (равен номеру следующего, если кольцо пусто).
    fn first_sequence(&self) -> u64 {
        // `stored` — сколько всего принято, `len` — сколько осталось: разница и есть номер самого старого.
        self.stats.stored.saturating_sub(self.samples.len() as u64)
    }

    /// Порядковый номер, который получит следующий принятый отсчёт.
    fn next_sequence(&self) -> u64 {
        self.stats.stored
    }
}

/// Кольцо последних отсчётов датчика: один писатель (поток датчика), много читателей.
/// Замок держится только на время копирования, поэтому 400 записей в секунду дёшевы.
#[derive(Debug)]
pub struct SampleRing<S: RingSample> {
    state: Mutex<RingState<S>>,
}

impl<S: RingSample> SampleRing<S> {
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            state: Mutex::new(RingState {
                samples: VecDeque::with_capacity(capacity.get()),
                capacity,
                stats: RingStats::default(),
                last_evicted_time: None,
            }),
        }
    }

    /// Записывает отсчёт (вызывает поток датчика).
    pub fn push(&self, sample: S) -> RingPushOutcome {
        let mut state = self.lock_state();
        if !sample.is_finite() {
            state.stats.rejected_non_finite += 1;
            return RingPushOutcome::RejectedNonFinite;
        }
        if state.samples.back().is_some_and(|last| sample.time() <= last.time()) {
            state.stats.rejected_out_of_order += 1;
            return RingPushOutcome::RejectedOutOfOrder;
        }
        let evicting = state.samples.len() == state.capacity.get();
        if evicting {
            let evicted_time = state.samples.pop_front().map(|oldest| oldest.time());
            state.last_evicted_time = evicted_time.or(state.last_evicted_time);
            state.stats.evicted += 1;
        }
        state.samples.push_back(sample);
        state.stats.stored += 1;
        if evicting {
            RingPushOutcome::StoredEvictingOldest
        } else {
            RingPushOutcome::Stored
        }
    }

    /// Отсчёты с меткой в `[from, to]` (включительно), по возрастанию времени. Не помнит, что уже
    /// отдано, и о вытеснении не сообщает — для «всё один раз с отчётом о потере» есть [`RingReader`].
    pub fn samples_between(&self, from: BoottimeNanos, to: BoottimeNanos) -> Vec<S> {
        let state = self.lock_state();
        Self::window_samples(&state, from, to)
    }

    /// То же окно `[from, to]`, что и [`Self::samples_between`], но с отчётом, цело ли его начало: читатель окна по
    /// времени (без курсора) иначе не узнал бы, что кольцо уже вытеснило часть запрошенного. Отсчёты и признак берутся
    /// под одним замком, поэтому согласованы. Окно, где `from > to`, пусто по определению и урезанным не считается.
    pub fn read_window(&self, from: BoottimeNanos, to: BoottimeNanos) -> RingWindow<S> {
        let state = self.lock_state();
        let start = match state.last_evicted_time {
            Some(last_evicted) if from <= to && last_evicted >= from => WindowStart::Evicted,
            _ => WindowStart::Intact,
        };
        RingWindow {
            samples: Self::window_samples(&state, from, to),
            start,
        }
    }

    /// Отсчёты с меткой в `[from, to]` из уже захваченного состояния.
    fn window_samples(state: &RingState<S>, from: BoottimeNanos, to: BoottimeNanos) -> Vec<S> {
        // Кольцо отсортировано по времени (push отвергает непорядок), поэтому границы — бинарный поиск.
        let start = state.samples.partition_point(|sample| sample.time() < from);
        let end = state.samples.partition_point(|sample| sample.time() <= to);
        if start >= end {
            return Vec::new();
        }
        state.samples.range(start..end).copied().collect()
    }

    /// Самый свежий отсчёт.
    pub fn latest(&self) -> Option<S> {
        self.lock_state().samples.back().copied()
    }

    /// Сколько отсчётов сейчас в кольце.
    pub fn len(&self) -> usize {
        self.lock_state().samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capacity(&self) -> NonZeroUsize {
        self.lock_state().capacity
    }

    pub fn stats(&self) -> RingStats {
        self.lock_state().stats
    }

    /// Читатель с самого старого отсчёта, что сейчас в кольце, и дальше — всё, что придёт.
    pub fn reader_from_oldest(self: &Arc<Self>) -> RingReader<S> {
        let first = self.lock_state().first_sequence();
        RingReader::new(Arc::clone(self), first)
    }

    /// Читатель «с этого момента»: уже лежащие в кольце отсчёты он не получит, только будущие.
    pub fn reader_from_now(self: &Arc<Self>) -> RingReader<S> {
        let next = self.lock_state().next_sequence();
        RingReader::new(Arc::clone(self), next)
    }

    /// Читатель с первого отсчёта, чья метка не раньше `from` (запас до момента старта записи).
    /// Если все лежащие отсчёты старше `from` — как [`Self::reader_from_now`]. Вытесненное ДО создания
    /// читателя потерей не считается: читатель ещё ничего не просил.
    pub fn reader_from_time(self: &Arc<Self>, from: BoottimeNanos) -> RingReader<S> {
        let start = {
            let state = self.lock_state();
            let skipped = state.samples.partition_point(|sample| sample.time() < from);
            state.first_sequence() + skipped as u64
        };
        RingReader::new(Arc::clone(self), start)
    }

    fn lock_state(&self) -> MutexGuard<'_, RingState<S>> {
        // Под замком нет кода, способного запаниковать посреди изменения (только операции
        // VecDeque и счётчики), поэтому после чужой паники состояние согласовано.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Позиция читателя после пачки: куда встать, если пачка принята (записана на диск).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReaderPosition {
    next_sequence: u64,
    last_read_time: Option<BoottimeNanos>,
}

/// Пачка «всё после курсора»: отсчёты по возрастанию времени и, если кольцо обогнало читателя, отчёт о потере.
#[derive(Debug, Clone, PartialEq)]
pub struct RingBatch<S> {
    /// Потеря ПЕРЕД первым отсчётом пачки (если она была). Пачка пуста только когда и потери нет.
    pub loss: Option<SampleLoss>,
    pub samples: Vec<S>,
    /// Куда встанет читатель после [`RingReader::acknowledge`].
    resume: ReaderPosition,
}

impl<S> RingBatch<S> {
    /// Нет ни отсчётов, ни потери.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty() && self.loss.is_none()
    }
}

/// Читатель кольца: курсор «следующий не отданный отсчёт». Независим от других читателей.
#[derive(Debug)]
pub struct RingReader<S: RingSample> {
    ring: Arc<SampleRing<S>>,
    position: ReaderPosition,
}

impl<S: RingSample> RingReader<S> {
    fn new(ring: Arc<SampleRing<S>>, next_sequence: u64) -> Self {
        Self {
            ring,
            position: ReaderPosition {
                next_sequence,
                last_read_time: None,
            },
        }
    }

    /// Забирает всё, что пришло после курсора, и сдвигает курсор. Для писателя на диск, который
    /// завершает сцену при любой ошибке записи, этого достаточно; если нужно двигать курсор только
    /// после успешной записи — [`Self::peek_available`] и [`Self::acknowledge`].
    pub fn read_available(&mut self) -> RingBatch<S> {
        let batch = self.peek_available();
        self.acknowledge(&batch);
        batch
    }

    /// Смотрит, что пришло после курсора, НЕ двигая его. Следующий вызов вернёт то же и ещё новое,
    /// пока пачка не принята через [`Self::acknowledge`].
    pub fn peek_available(&self) -> RingBatch<S> {
        let state = self.ring.lock_state();
        let first = state.first_sequence();
        let cursor = self.position.next_sequence;
        let loss = (cursor < first).then(|| SampleLoss {
            lost_samples: first - cursor,
            after: self.position.last_read_time,
            // Потеря означает вытеснение, значит кольцо не пусто и самый старый отсчёт существует.
            before: state
                .samples
                .front()
                .map_or(BoottimeNanos::from_nanos(0), RingSample::time),
        });
        let skip = usize::try_from(cursor.saturating_sub(first)).unwrap_or(usize::MAX);
        let samples: Vec<S> = state.samples.iter().skip(skip).copied().collect();
        let last_read_time = samples.last().map(RingSample::time).or(self.position.last_read_time);
        RingBatch {
            loss,
            samples,
            resume: ReaderPosition {
                next_sequence: state.next_sequence(),
                last_read_time,
            },
        }
    }

    /// Принимает пачку, полученную от [`Self::peek_available`]: курсор встаёт за её последним отсчётом.
    /// Пачка, которая не продвигает курсор вперёд (устаревшая), игнорируется — курсор назад не идёт.
    pub fn acknowledge(&mut self, batch: &RingBatch<S>) {
        if batch.resume.next_sequence >= self.position.next_sequence {
            self.position = batch.resume;
        }
    }
}

#[cfg(test)]
mod tests;
