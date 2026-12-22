//! Место потока в очереди ходов: лежит в переменной этого потока и наследуется потоками, которые он создаёт.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Instant;

use super::table::{SeatId, TurnTable};

thread_local! {
    /// Место текущего потока. `None` — поток не ведут: это телефон, живой режим или служебный поток (диск, звук окна).
    static CURRENT: RefCell<Option<Seat>> = const { RefCell::new(None) };
}

/// Место за столом: чей стол и который по счёту.
#[derive(Debug, Clone)]
pub(super) struct Seat {
    table: Arc<TurnTable>,
    id: SeatId,
}

impl Seat {
    /// Отдаёт ход и спит, пока водитель не вернёт его (или не распустит очередь).
    pub(super) fn hand_over_turn(&self) {
        self.table.hand_over(self.id);
    }

    /// Даёт ли водитель ходы сейчас.
    pub(super) fn is_driven(&self) -> bool {
        !self.table.is_dismissed()
    }

    /// Часы водителя. После роспуска остаются теми же: предел, начатый по ним, по ним и кончается.
    pub(super) fn now(&self) -> Instant {
        self.table.now()
    }
}

/// Место текущего потока, если его ведут.
pub(super) fn current() -> Option<Seat> {
    CURRENT.with(|seat| seat.borrow().clone()).filter(Seat::is_driven)
}

/// Поток начал новое ожидание — значит, прошлое кончилось делом.
pub(super) fn begin_wait() -> Option<Seat> {
    let seat = current()?;
    seat.table.note_work(seat.id);
    Some(seat)
}

/// Занимает место для потока, который сейчас будет создан.
pub(super) fn reserve_for_child() -> Option<ReservedSeat> {
    let parent = current()?;
    let name = std::thread::current().name().unwrap_or("без имени").to_owned();
    Some(ReservedSeat::new(&parent.table, format!("создан потоком {name}")))
}

/// Место занято, поток ещё не пришёл. Если поток так и не создали, место освобождается само.
#[derive(Debug)]
pub(super) struct ReservedSeat {
    seat: Seat,
    /// Место перешло к потоку: освобождать его будет [`OccupiedSeat`].
    handed_to_thread: bool,
}

impl ReservedSeat {
    pub(super) fn new(table: &Arc<TurnTable>, name: String) -> Self {
        Self {
            seat: Seat {
                table: Arc::clone(table),
                id: table.add_seat(name),
            },
            handed_to_thread: false,
        }
    }

    pub(super) fn id(&self) -> SeatId {
        self.seat.id
    }

    /// Зовёт новый поток первым делом: садится на место и ждёт первого хода.
    pub(super) fn occupy(mut self) -> OccupiedSeat {
        self.handed_to_thread = true;
        let seat = self.seat.clone();
        if let Some(name) = std::thread::current().name() {
            seat.table.rename_seat(seat.id, name);
        }
        CURRENT.with(|current| *current.borrow_mut() = Some(seat.clone()));
        seat.table.wait_first_turn(seat.id);
        OccupiedSeat { seat }
    }
}

impl Drop for ReservedSeat {
    fn drop(&mut self) {
        if !self.handed_to_thread {
            self.seat.table.leave(self.seat.id);
        }
    }
}

/// Поток сидит на месте. Уничтожение (конец потока, в том числе паникой) возвращает ход и освобождает место.
#[derive(Debug)]
pub(super) struct OccupiedSeat {
    seat: Seat,
}

impl Drop for OccupiedSeat {
    fn drop(&mut self) {
        CURRENT.with(|current| *current.borrow_mut() = None);
        self.seat.table.leave(self.seat.id);
    }
}
