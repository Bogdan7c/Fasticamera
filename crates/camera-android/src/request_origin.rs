//! Опознание запросов: «какой запрос породил этот результат» (сессия 08) и «с какой меткой
//! экспозиции он ушёл» (14q, решение 344).
//!
//! Каждый запрос получает через `ACaptureRequest_setUserContext` **целочисленный ключ**, а не
//! указатель на данные: NDK хранит и возвращает его в колбэках как `void*`, мы его никогда не
//! разыменовываем. Значит висячего указателя быть не может в принципе, а время жизни записей
//! определяет только эта таблица. Таблица живёт в контексте результатов сессии и освобождается
//! вместе с устройством — после `ACameraDevice_close`, когда колбэки запросов уже не придут.
//! Контекст запоминается в момент отправки: кадры заменённого повторяющегося запроса приходят со
//! своим прежним ключом (NDK, `ACaptureRequest_setUserContext`).
//!
//! Правила ключей:
//! * `0` (null) — контекст не передан: [`OriginLookup::NoContext`], метки нет. Если бы null значил
//!   повтор, контекст, потерянный на пути в колбэк, выглядел бы как успех;
//! * **повторяющиеся** запросы — ключи со старшим битом ([`REPEATING_KEY_FLAG`]): происхождение
//!   `Repeating` читается из самого ключа и не теряется никогда. Каждая замена повторяющегося
//!   запроса получает новый ключ и запись с меткой экспозиции; таблица помнит последние
//!   `repeating_requests` записей — кадры отстают от запроса на 7–8 кадров, а смена EV пальцем
//!   перестраивает запрос несколько раз подряд. Текущий запрос — всегда самый новый и не вытесняется;
//!   у кадров вытесненного метка `Lost` (замер их пропустит), происхождение остаётся `Repeating`;
//! * разовые запросы (триггер, кадры серии, кадр со вспышкой) получают уникальные ключи начиная с
//!   [`FIRST_ONE_SHOT_KEY`] (без старшего бита) и регистрируются **до** отправки: колбэк на потоке
//!   looper-а может сработать раньше, чем вернётся вызов отправки;
//! * запись разового снимается, когда пришёл результат или провал кадра ([`RequestOriginTable::settle`]),
//!   либо отправка не удалась ([`RequestOriginTable::unregister`]); таблица ограничена, при
//!   переполнении вытесняется самая старая запись со счётом, а её результат станет `Unknown`.
//!
//! Номер повторяющегося запроса (FR40, [`RequestTicket`]) едет в той же записи, что и метка экспозиции, и
//! возвращается тем же ответом ([`RequestEcho`]): «опознан — метка и номер» либо «потерян — ни того ни другого».
//! Разовые запросы номера не имеют. Номер в запрос Camera2 не попадает, только в таблицу и в эхо.
//!
//! Запасной путь, если на телефоне контекст не доживёт до колбэков (проверяет smoke `3a`):
//! сопоставлять по номеру кадра из `onCaptureStarted` — отправка возвращает `captureSequenceId`,
//! а номера кадров серии идут подряд. Здесь он не реализован.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::request_ticket::RequestTicket;
use camera_contract::three_a::RequestOrigin;

/// Старший бит ключа: «это повторяющийся запрос». Разовые ключи этого бита не получают никогда.
pub const REPEATING_KEY_FLAG: usize = 1 << (usize::BITS - 1);

/// Первый ключ разовых запросов (0 — «нет контекста»).
pub const FIRST_ONE_SHOT_KEY: usize = 1;

/// Ключ запроса, как он лежит в `void*` контекста.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestKey(usize);

impl RequestKey {
    /// Число для `void*` контекста.
    pub fn as_raw(self) -> usize {
        self.0
    }
}

/// Итог поиска происхождения по значению контекста из колбэка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginLookup {
    /// Запрос опознан.
    Known(RequestOrigin),
    /// Контекст пуст (null): NDK ничего не вернул.
    NoContext,
    /// Ключ незнаком: запись уже снята или вытеснена.
    Unregistered,
}

impl OriginLookup {
    /// Происхождение для события: неопознанное — `Unknown` (счётчик ведёт вызывающий).
    pub fn origin(self) -> RequestOrigin {
        match self {
            OriginLookup::Known(origin) => origin,
            OriginLookup::NoContext | OriginLookup::Unregistered => RequestOrigin::Unknown,
        }
    }
}

/// Итог регистрации запроса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registration {
    pub key: RequestKey,
    /// Таблица была полна: вытеснена самая старая запись разового запроса (её результат станет `Unknown`).
    pub evicted_oldest: bool,
}

/// Итог принятия повторяющегося запроса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatingCommit {
    /// Сколько записей самых старых повторяющихся вытеснено (их отставшие кадры потеряют метку).
    pub evicted: usize,
}

/// Сколько записей держит таблица.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginTableCapacity {
    /// Сколько разовых запросов могут быть «в полёте» одновременно (минимум 1).
    pub one_shot_requests: usize,
    /// Сколько последних повторяющихся запросов помнят свою метку (минимум 1 — текущий).
    pub repeating_requests: usize,
}

/// Запись разового запроса.
#[derive(Debug, Clone, Copy)]
struct OneShotEntry {
    key: usize,
    origin: RequestOrigin,
    stamp: ExposureStamp,
}

/// Запись повторяющегося запроса: метка и номер, происхождение — в самом ключе.
#[derive(Debug, Clone, Copy)]
struct RepeatingEntry {
    key: usize,
    stamp: ExposureStamp,
    /// Номер запроса, присвоенный движком при отправке (FR40).
    ticket: RequestTicket,
    /// Пришёл ли уже хоть один кадр этого запроса после того, как его заменили (для журнала приёмки).
    seen_after_replacement: bool,
}

/// Что таблица помнит о запросе, породившем результат: метка экспозиции и номер приходят **одним** ответом, поэтому
/// «опознан» и «потерян» — одно понятие для обоих, а не две независимые проверки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RequestEcho {
    /// Запись жива. Номер есть только у повторяющегося запроса; у разового — `None`.
    Identified {
        exposure_stamp: ExposureStamp,
        request_ticket: Option<RequestTicket>,
    },
    /// Записи нет (пустой контекст, незнакомый ключ, вытесненная запись): метка и номер потеряны вместе.
    Lost,
}

impl RequestEcho {
    /// Метка экспозиции для результата кадра.
    pub fn exposure_stamp(self) -> FrameExposureStamp {
        match self {
            RequestEcho::Identified { exposure_stamp, .. } => FrameExposureStamp::echoed(exposure_stamp),
            RequestEcho::Lost => FrameExposureStamp::Lost,
        }
    }

    /// Номер повторяющегося запроса для результата кадра; потерянная запись и разовый запрос — `None`.
    pub fn request_ticket(self) -> Option<RequestTicket> {
        match self {
            RequestEcho::Identified { request_ticket, .. } => request_ticket,
            RequestEcho::Lost => None,
        }
    }
}

/// Чей кадр пришёл: текущего повторяющегося запроса или уже заменённого (его кадры ещё были в пути).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RepeatingResultAge {
    /// Кадр самого нового повторяющегося запроса.
    Current,
    /// Кадр заменённого запроса; `first` — первый такой кадр после замены. Метка — его собственная.
    Replaced { first: bool, stamp: ExposureStamp },
    /// Ключ не повторяющегося или запись уже вытеснена.
    NotTracked,
}

#[derive(Debug)]
struct TableState {
    next_one_shot_key: usize,
    one_shots: VecDeque<OneShotEntry>,
    next_repeating_number: usize,
    repeating: VecDeque<RepeatingEntry>,
}

/// Таблица происхождений и меток экспозиции запросов сессии.
#[derive(Debug)]
pub struct RequestOriginTable {
    capacity: OriginTableCapacity,
    state: Mutex<TableState>,
}

impl RequestOriginTable {
    /// Таблица с этими ёмкостями (ноль поднимается до 1: самый новый запрос помнится всегда).
    pub fn new(capacity: OriginTableCapacity) -> Self {
        Self {
            capacity: OriginTableCapacity {
                one_shot_requests: capacity.one_shot_requests.max(1),
                repeating_requests: capacity.repeating_requests.max(1),
            },
            state: Mutex::new(TableState {
                next_one_shot_key: FIRST_ONE_SHOT_KEY,
                one_shots: VecDeque::new(),
                next_repeating_number: 1,
                repeating: VecDeque::new(),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, TableState> {
        // Паника другого колбэка под замком не должна глушить опознание следующих результатов.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Регистрирует разовый запрос с его меткой экспозиции и выдаёт его ключ.
    pub fn register(&self, origin: RequestOrigin, stamp: ExposureStamp) -> Registration {
        let mut state = self.state();
        let key = state.next_one_shot_key;
        state.next_one_shot_key = next_one_shot_key(key);
        let evicted_oldest = state.one_shots.len() >= self.capacity.one_shot_requests;
        if evicted_oldest {
            state.one_shots.pop_front();
        }
        state.one_shots.push_back(OneShotEntry { key, origin, stamp });
        Registration {
            key: RequestKey(key),
            evicted_oldest,
        }
    }

    /// Заводит запись нового повторяющегося запроса (замены прежнего) с его меткой и номером и выдаёт ключ. Вызывается
    /// **до** отправки: первый кадр может прийти раньше, чем вернётся вызов. Старые записи здесь не вытесняются —
    /// это делает [`Self::commit_repeating`], когда NDK запрос принял; иначе неудачная отправка вытеснила бы
    /// запись запроса, который на самом деле идёт.
    pub fn begin_repeating(&self, stamp: ExposureStamp, ticket: RequestTicket) -> RequestKey {
        let mut state = self.state();
        let number = state.next_repeating_number;
        state.next_repeating_number = next_repeating_number(number);
        let key = REPEATING_KEY_FLAG | number;
        state.repeating.push_back(RepeatingEntry {
            key,
            stamp,
            ticket,
            seen_after_replacement: false,
        });
        RequestKey(key)
    }

    /// NDK принял повторяющийся запрос `key`: он теперь текущий, а записи сверх ёмкости (самые старые)
    /// вытесняются. Записи прежних остаются, пока помещаются: их кадры ещё в пути.
    pub fn commit_repeating(&self, key: RequestKey) -> RepeatingCommit {
        let mut state = self.state();
        let mut evicted = 0;
        while state.repeating.len() > self.capacity.repeating_requests
            && state.repeating.front().is_some_and(|entry| entry.key != key.as_raw())
        {
            state.repeating.pop_front();
            evicted += 1;
        }
        RepeatingCommit { evicted }
    }

    /// Отправка повторяющегося запроса `key` не удалась: его запись снимается, прежние не тронуты — текущим
    /// остаётся тот, что шёл до попытки.
    pub fn withdraw_repeating(&self, key: RequestKey) {
        self.state().repeating.retain(|entry| entry.key != key.as_raw());
    }

    /// Находит происхождение по значению контекста из колбэка (запись остаётся).
    pub fn resolve(&self, raw_context: usize) -> OriginLookup {
        if raw_context == 0 {
            return OriginLookup::NoContext;
        }
        if is_repeating_key(raw_context) {
            // Происхождение — в самом ключе: даже вытесненная запись остаётся «повторяющимся».
            return OriginLookup::Known(RequestOrigin::Repeating);
        }
        self.state()
            .one_shots
            .iter()
            .find(|entry| entry.key == raw_context)
            .map_or(OriginLookup::Unregistered, |entry| OriginLookup::Known(entry.origin))
    }

    /// Метка экспозиции и номер запроса по значению контекста из колбэка. Нет записи — [`RequestEcho::Lost`]:
    /// чужую метку или номер (например, текущего запроса) не подставляем.
    pub fn echo(&self, raw_context: usize) -> RequestEcho {
        if raw_context == 0 {
            return RequestEcho::Lost;
        }
        let state = self.state();
        if is_repeating_key(raw_context) {
            state
                .repeating
                .iter()
                .find(|entry| entry.key == raw_context)
                .map_or(RequestEcho::Lost, |entry| RequestEcho::Identified {
                    exposure_stamp: entry.stamp,
                    request_ticket: Some(entry.ticket),
                })
        } else {
            state
                .one_shots
                .iter()
                .find(|entry| entry.key == raw_context)
                .map_or(RequestEcho::Lost, |entry| RequestEcho::Identified {
                    exposure_stamp: entry.stamp,
                    request_ticket: None,
                })
        }
    }

    /// Отмечает результат повторяющегося запроса и говорит, чей он: текущего или заменённого. Нужен приёмке
    /// на телефоне: кадры заменённого запроса обязаны приходить со своим прежним ключом (NDK запоминает контекст
    /// при отправке), иначе метка компенсации у отставших кадров была бы чужой.
    pub fn note_repeating_result(&self, raw_context: usize) -> RepeatingResultAge {
        if !is_repeating_key(raw_context) {
            return RepeatingResultAge::NotTracked;
        }
        let mut state = self.state();
        let newest = state.repeating.back().map(|entry| entry.key);
        let Some(entry) = state.repeating.iter_mut().find(|entry| entry.key == raw_context) else {
            return RepeatingResultAge::NotTracked;
        };
        if newest == Some(entry.key) {
            return RepeatingResultAge::Current;
        }
        let first = !entry.seen_after_replacement;
        entry.seen_after_replacement = true;
        RepeatingResultAge::Replaced {
            first,
            stamp: entry.stamp,
        }
    }

    /// Снимает запись разового запроса после его результата или провала. Ключи, которых нет
    /// (повторяющийся, пустой, уже снятый), молча не трогают таблицу — это не ошибка: результатов у
    /// повторяющегося много, его записи вытесняет только новый повторяющийся.
    pub fn settle(&self, raw_context: usize) {
        if is_repeating_key(raw_context) {
            return;
        }
        self.state().one_shots.retain(|entry| entry.key != raw_context);
    }

    /// Снимает запись, если отправка запроса не удалась. Тот же смысл, что `settle`, отдельное имя —
    /// чтобы на месте вызова было видно, зачем.
    pub fn unregister(&self, key: RequestKey) {
        self.settle(key.as_raw());
    }

    /// Сколько разовых запросов сейчас ждут результата.
    pub fn pending(&self) -> usize {
        self.state().one_shots.len()
    }
}

/// Ключ повторяющегося запроса?
fn is_repeating_key(raw_context: usize) -> bool {
    raw_context & REPEATING_KEY_FLAG != 0
}

/// Следующий разовый ключ: без старшего бита и без 0 даже при (недостижимом) переполнении.
fn next_one_shot_key(key: usize) -> usize {
    let next = key.wrapping_add(1);
    if next == 0 || is_repeating_key(next) {
        FIRST_ONE_SHOT_KEY
    } else {
        next
    }
}

/// Следующий номер повторяющегося: от 1 до старшего бита (номер 0 дал бы голый флаг — тоже годен,
/// но так проще читать журналы: номера идут с 1).
fn next_repeating_number(number: usize) -> usize {
    let next = number.wrapping_add(1);
    if next == 0 || is_repeating_key(next) { 1 } else { next }
}

#[cfg(test)]
#[path = "request_origin_tests.rs"]
mod tests;
