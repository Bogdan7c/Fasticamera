//! Номер повторяющегося запроса к камере (FR40): «какой именно запрос породил этот кадр».
//!
//! Зачем. Метка экспозиции ([`crate::exposure_stamp`]) говорит, с какой компенсацией посчитан запрос,
//! но не отличает два запроса с одинаковой меткой. Журналу полёта нужна связь «кадр → запрос»
//! явным ключом, а не арифметикой по времени (E2/FR40): с номера запроса начинается цепочка
//! «замер → вердикт → запрос → кадр с этим запросом».
//!
//! Путь номера: движок нумерует повторяющийся запрос **в момент отправки** (только когда запрос
//! действительно уходит — см. `CameraBackend::set_repeating_request`), бэкенд кладёт номер в таблицу
//! происхождений рядом с меткой экспозиции и возвращает вместе с результатом каждого кадра этого
//! запроса ([`crate::three_a::ThreeAResultState::request_ticket`]). Номер **не входит** в сравнение
//! «нужен ли новый запрос» и **не попадает** в сам запрос Camera2 — поведение камеры он не меняет.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Номер повторяющегося запроса, присвоенный движком при отправке. Монотонно растёт с 1 в пределах
/// жизни движка; один счётчик на все пути повторяющихся запросов (основной, тёплые, вторичная камера).
///
/// Номер расходуется на попытку отправки, даже неудачную: пропуски в нумерации допустимы, повторов нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestTicket(u64);

impl RequestTicket {
    /// Первый номер, который выдаёт движок.
    pub const FIRST: Self = Self(1);

    /// Номер из числа (для чтения записей журнала и тестов).
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Число номера, как его пишут в записи.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Следующий номер. Переполнение `u64` недостижимо (по запросу в наносекунду это сотни лет), но
    /// насыщение лучше паники: повтор последнего номера безвреден для приёмки, а падение камеры — нет.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for RequestTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "#{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_are_ordered_and_next_advances_by_one() {
        let first = RequestTicket::FIRST;
        assert_eq!(first.get(), 1);
        assert_eq!(first.next().get(), 2);
        assert!(first < first.next());
        assert_eq!(RequestTicket::from_raw(7).next(), RequestTicket::from_raw(8));
    }

    #[test]
    fn next_saturates_instead_of_wrapping() {
        let last = RequestTicket::from_raw(u64::MAX);
        assert_eq!(last.next(), last);
    }

    #[test]
    fn ticket_is_written_as_a_bare_number() {
        let json = serde_json::to_string(&RequestTicket::from_raw(42)).expect("запись номера");
        assert_eq!(json, "42");
        let back: RequestTicket = serde_json::from_str(&json).expect("чтение номера");
        assert_eq!(back, RequestTicket::from_raw(42));
    }
}
