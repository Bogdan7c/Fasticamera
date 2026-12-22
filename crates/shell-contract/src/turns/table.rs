//! Стол ходов: водитель даёт ход потокам приложения по одному, всегда в одном порядке.
//!
//! # Что это гарантирует
//! Между двумя сдвигами часов каждый поток выполняет одну и ту же последовательность действий, а потоки чередуются
//! одинаково. Загрузка процессора меняет только то, сколько это длится. Недетерминированным может остаться лишь то,
//! что приходит из-за стола: видеокарта, диск, служебные потоки. Их ответов нужно дожидаться внутри своего хода.
//!
//! # Кто чем владеет
//! Стол владеет очередью и ходом. О том, что поток делает, он не знает: ему известно только, начинал ли поток новое
//! ожидание с прошлого раза ([`super::Wait`]). Порядок событий кадра — дело водителя, а не стола.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::seat::ReservedSeat;
use crate::time_source::SharedTimeSource;

/// Пределы терпения водителя. Оба — страховка от зависания, на результат прогона они не влияют.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnLimits {
    /// Сколько НАСТОЯЩЕГО времени поток может держать ход. Больше — он ждёт чего-то мимо очереди.
    pub longest_turn: Duration,
    /// Сколько кругов подряд потоки могут находить себе дела при стоящих часах. Больше — они гоняют дело по кругу.
    pub most_rounds: u32,
}

/// Почему водитель не дождался тишины.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnError {
    /// Поток держит ход дольше предела: спит на настоящем ожидании или работает невозможно долго.
    #[error("пошаговый водитель: поток «{thread}» не вернул ход за {waited:?}")]
    TurnNotReturned { thread: String, waited: Duration },
    /// Потоки не успокаиваются при стоящих часах.
    #[error("пошаговый водитель: за {rounds} кругов потоки не успокоились, заняты: {busy}")]
    NeverSettles { rounds: u32, busy: String },
    /// Очередь уже распущена.
    #[error("пошаговый водитель: очередь ходов распущена")]
    Dismissed,
}

/// Номер места. Места не переиспользуются: порядок обхода не должен зависеть от того, кто когда ушёл.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SeatId(usize);

/// Что известно о месте.
#[derive(Debug)]
struct SeatState {
    name: String,
    /// Поток закончился или не был создан.
    left: bool,
    /// Сколько ожиданий поток начал: растёт, когда он сделал дело.
    works: u64,
    /// Личный звонок: ход будит только своего.
    called: Arc<Condvar>,
}

#[derive(Debug, Default)]
struct TableState {
    seats: Vec<SeatState>,
    /// У кого ход. `None` — у водителя.
    turn: Option<usize>,
    /// Когда по настоящим часам водитель распустил очередь; `None` — ведёт.
    dismissed_at: Option<Instant>,
}

/// Очередь ходов потоков одного приложения.
#[derive(Debug)]
pub struct TurnTable {
    state: Mutex<TableState>,
    /// Ход вернулся к водителю.
    returned: Condvar,
    time: SharedTimeSource,
    limits: TurnLimits,
}

impl TurnTable {
    /// Пустой стол. `time` — часы, которые двигает водитель: по ним считаются пределы ожиданий.
    pub fn new(time: SharedTimeSource, limits: TurnLimits) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            returned: Condvar::new(),
            time,
            limits,
        })
    }

    /// Запускает поток за столом. Все потоки, которые он создаст через [`super::spawn`], сядут за тот же стол.
    pub fn spawn<Output, Body>(self: &Arc<Self>, name: &str, body: Body) -> std::io::Result<SeatedThread<Output>>
    where
        Body: FnOnce() -> Output + Send + 'static,
        Output: Send + 'static,
    {
        let reserved = ReservedSeat::new(self, name.to_owned());
        let seat = reserved.id();
        let thread = thread::Builder::new().name(name.to_owned()).spawn(move || {
            let _occupied = reserved.occupy();
            body()
        })?;
        Ok(SeatedThread {
            table: Arc::clone(self),
            seat,
            thread,
        })
    }

    /// Даёт ходы по кругу, пока за полный круг никто не нашёл себе дела.
    ///
    /// Новые потоки садятся в конец и получают ход в этом же круге.
    ///
    /// # Errors
    /// [`TurnError`]: поток застрял, потоки не успокаиваются или очередь распущена.
    pub fn settle(&self) -> Result<(), TurnError> {
        for _ in 0..self.limits.most_rounds {
            if !self.run_round()? {
                return Ok(());
            }
        }
        Err(TurnError::NeverSettles {
            rounds: self.limits.most_rounds,
            busy: self.busy_seats()?,
        })
    }

    /// Распускает очередь: все потоки просыпаются и дальше живут обычной жизнью. Повторный вызов безвреден.
    ///
    /// Зовётся в конце прогона и при ошибке водителя — иначе приложение нельзя было бы ни закрыть, ни дождаться.
    pub fn dismiss(&self) {
        let mut state = self.lock();
        state.dismissed_at.get_or_insert_with(Instant::now);
        state.turn = None;
        for seat in &state.seats {
            seat.called.notify_all();
        }
        self.returned.notify_all();
    }

    /// Один круг; `true` — кто-то работал.
    fn run_round(&self) -> Result<bool, TurnError> {
        let mut anyone_worked = false;
        let mut seat = 0;
        // Длина перечитывается: поток мог создать новых.
        while seat < self.lock().seats.len() {
            anyone_worked |= self.give_turn(seat)?;
            seat += 1;
        }
        Ok(anyone_worked)
    }

    /// Даёт ход одному месту и ждёт его возврата; `true` — поток что-то сделал.
    fn give_turn(&self, seat: usize) -> Result<bool, TurnError> {
        let mut state = self.lock();
        if state.dismissed_at.is_some() {
            return Err(TurnError::Dismissed);
        }
        if state.seats[seat].left {
            return Ok(false);
        }
        let works_before = state.seats[seat].works;
        state.turn = Some(seat);
        state.seats[seat].called.notify_all();
        let given_at = Instant::now();
        while state.turn == Some(seat) && state.dismissed_at.is_none() {
            let waited = given_at.elapsed();
            if waited >= self.limits.longest_turn {
                return Err(TurnError::TurnNotReturned {
                    thread: state.seats[seat].name.clone(),
                    waited,
                });
            }
            state = self
                .returned
                .wait_timeout(state, self.limits.longest_turn - waited)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if state.dismissed_at.is_some() {
            return Err(TurnError::Dismissed);
        }
        let seat = &state.seats[seat];
        // Ушедший поток тоже поработал: его последствия должны увидеть остальные.
        Ok(seat.left || seat.works != works_before)
    }

    /// Имена тех, кто находит себе дела и в ещё одном круге: для сообщения об ошибке.
    fn busy_seats(&self) -> Result<String, TurnError> {
        let count = self.lock().seats.len();
        let mut busy = Vec::new();
        for seat in 0..count {
            if self.give_turn(seat)? {
                busy.push(self.lock().seats[seat].name.clone());
            }
        }
        Ok(busy.join(", "))
    }

    // ---- сторона потоков ----

    pub(super) fn add_seat(&self, name: String) -> SeatId {
        let mut state = self.lock();
        state.seats.push(SeatState {
            name,
            left: false,
            works: 0,
            called: Arc::new(Condvar::new()),
        });
        SeatId(state.seats.len() - 1)
    }

    pub(super) fn rename_seat(&self, id: SeatId, name: &str) {
        name.clone_into(&mut self.lock().seats[id.0].name);
    }

    /// Поток сделал дело с прошлого ожидания.
    pub(super) fn note_work(&self, id: SeatId) {
        self.lock().seats[id.0].works += 1;
    }

    /// Возвращает ход водителю и ждёт следующего.
    pub(super) fn hand_over(&self, id: SeatId) {
        let mut state = self.lock();
        self.give_back(&mut state, id);
        self.wait_turn(state, id);
    }

    /// Ждёт первого хода: у нового потока хода ещё нет, возвращать нечего.
    pub(super) fn wait_first_turn(&self, id: SeatId) {
        self.wait_turn(self.lock(), id);
    }

    /// Поток уходит насовсем.
    pub(super) fn leave(&self, id: SeatId) {
        let mut state = self.lock();
        state.seats[id.0].left = true;
        self.give_back(&mut state, id);
    }

    pub(super) fn is_dismissed(&self) -> bool {
        self.lock().dismissed_at.is_some()
    }

    /// «Сейчас» для пределов ожиданий. После роспуска часы водителя стоят навсегда, поэтому к ним прибавляется
    /// настоящее время с этого момента: иначе ожидание, начатое под водителем, никогда бы не истекло.
    pub(super) fn now(&self) -> Instant {
        let since_dismissal = self.lock().dismissed_at.map(|dismissed_at| dismissed_at.elapsed());
        self.time.instant() + since_dismissal.unwrap_or_default()
    }

    fn give_back(&self, state: &mut TableState, id: SeatId) {
        if state.turn == Some(id.0) {
            state.turn = None;
            self.returned.notify_all();
        }
    }

    fn wait_turn(&self, mut state: MutexGuard<'_, TableState>, id: SeatId) {
        let called = Arc::clone(&state.seats[id.0].called);
        while state.turn != Some(id.0) && state.dismissed_at.is_none() {
            state = called.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn lock(&self) -> MutexGuard<'_, TableState> {
        // Под замком только простые присваивания: паника потока не оставляет состояние разорванным.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Поток, посаженный за стол водителем: водитель узнаёт о его конце, не дожидаясь по настоящим часам.
#[derive(Debug)]
pub struct SeatedThread<Output> {
    table: Arc<TurnTable>,
    seat: SeatId,
    thread: JoinHandle<Output>,
}

impl<Output> SeatedThread<Output> {
    /// Кончил ли поток своё дело. Ответ меняется только в его ход, поэтому между прогонами одинаков.
    pub fn is_finished(&self) -> bool {
        self.table.lock().seats[self.seat.0].left
    }

    /// Забирает итог; `Err` — поток упал паникой. Незаконченный поток здесь ждать нельзя: ему нужны ходы.
    pub fn join(self) -> thread::Result<Output> {
        self.thread.join()
    }
}

/// Стол, брошенный водителем (в том числе паникой теста), не держит потоки приложения.
///
/// Сам стол уничтожить нельзя, пока за ним сидят потоки, поэтому роспуск привязан к владельцу-водителю.
#[derive(Debug)]
pub struct DismissOnDrop(pub Arc<TurnTable>);

impl Drop for DismissOnDrop {
    fn drop(&mut self) {
        self.0.dismiss();
    }
}
