//! Очередь запросов системного Android SAF-пикера (`ACTION_OPEN_DOCUMENT_TREE`): единственный
//! владелец открытого запроса между потоком рендера/экрана и маршрутизатором событий.
//!
//! Инварианты:
//! * открыт **не больше одного** пикера: пока запрос ждёт ответа, новый не уходит платформе, а получает
//!   [`SafRequestOutcome::AlreadyInFlight`] (двойное касание не открывает второй системный экран);
//! * каждый ответ платформы получает явный итог [`SafResultDelivery`]: чужой/устаревший номер и «сирота»
//!   (ответ без открытого запроса на стороне платформы) считаются и пишутся в лог, а не теряются молча;
//! * открытый запрос закрывается только ответом платформы на **его** номер или отказом платформы открыть пикер.
//!   Ответ, которым запрос закрыт, не теряется: если приёмника нет или он не принял ответ
//!   ([`SafSinkDelivery::Undelivered`]), ответ **паркуется** в малой ограниченной очереди и повторно отдаётся при
//!   подключении нового приёмника ([`SafPickerBroker::set_sink`]) и по такту маршрутизатора
//!   ([`SafPickerBroker::redeliver_parked`]). Иначе экран остался бы в ожидании навсегда, а выбранный каталог
//!   держал бы постоянное право, которого никто не примет. Переполнение очереди вытесняет самый старый ответ
//!   с предупреждением и счётчиком — не молча.
//! * запрос закрывает и «поздний» ответ `Unavailable` на номер открытого запроса (Kotlin бросает пикер, когда
//!   Activity пересоздана под ним, и сообщает об этом обычным путём): запрос закрывается, приёмник получает ответ,
//!   следующий запрос принимается.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{
    SafPickAcceptance, SafPickOutcome, SafPickRequest, SafPickRequestId, SafPickResult, SafStorageService,
};

/// Принял ли приёмник ответ пикера. Намерение, а не `bool`: от этого зависит, закрыт ли путь ответа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafSinkDelivery {
    /// Приёмник взял ответ: дальше за него отвечает он.
    Accepted,
    /// Приёмник не смог взять ответ (очередь экрана полна, экрана уже нет): брокер припаркует его и отдаст позже.
    Undelivered,
}

/// Получатель итогов выбора каталога/USB OTG через SAF.
pub trait SafResultSink: Send + Sync {
    /// Отдаёт ответ приёмнику. Вызывается вне замков брокера.
    fn deliver(&self, result: SafPickResult) -> SafSinkDelivery;
}

/// Замыкание-приёмник (тесты и простые сборки) принимает всё: отказывать ему нечем.
impl<F> SafResultSink for F
where
    F: Fn(SafPickResult) + Send + Sync,
{
    fn deliver(&self, result: SafPickResult) -> SafSinkDelivery {
        self(result);
        SafSinkDelivery::Accepted
    }
}

/// Номер, которым платформа помечает ответ пикера без открытого запроса на своей стороне
/// (`SafStorageBridge.ORPHAN_REQUEST_ID`). Брокер номеров с нуля не выдаёт (счёт идёт с единицы).
const ORPHAN_REQUEST_ID: SafPickRequestId = SafPickRequestId(0);

const LOG_TARGET: &str = "fasticamera::saf_picker";

/// Исход постановки запроса SAF-пикера платформе.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafRequestOutcome {
    /// Запрос принят очередью платформы, пикер откроется.
    Shown,
    /// Пикер уже открыт по запросу `open`: второй не открывается, платформа не вызывалась.
    /// Ответ придёт на номер `open` — его и надо ждать.
    AlreadyInFlight { open: SafPickRequestId },
    /// Activity не подключена.
    NotAttached,
    /// Очередь команд платформы заполнена.
    Backpressure,
}

/// Итог доставки ответа платформы приёмнику.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafResultDelivery {
    /// Ответ принят приёмником открытого запроса.
    Forwarded,
    /// Запрос закрыт ответом, но отдать его сейчас некому (приёмника нет) или приёмник отказал: ответ припаркован
    /// и будет отдан при подключении приёмника / по такту маршрутизатора.
    Parked,
    /// Номер не совпал с открытым запросом (или открытого нет): ответ посчитан и отброшен,
    /// открытый запрос (если есть) продолжает ждать свой ответ.
    Stale,
    /// Платформа прислала ответ, не зная его запроса (процесс пересоздан, пока пикер был открыт):
    /// посчитан и отброшен. Постоянного права на такой каталог платформа не берёт.
    Orphan,
}

/// Сколько ответов брокер держит припаркованными. Запрос открыт один, поэтому ответ в очереди — редкость
/// (экран переустановили / очередь экрана была полна); небольшой предел защищает от бесконечного роста, если приёмник
/// не вернётся.
const MAX_PARKED_RESULTS: usize = 4;

/// Почему ответ припаркован (для счётчиков и журнала).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkReason {
    NoSink,
    SinkRefused,
}

/// Диагностические счётчики SAF-брокера.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SafPickerStats {
    pub stale_results: u64,
    pub orphan_results: u64,
    /// Ответы, припаркованные потому, что приёмника не было.
    pub results_without_sink: u64,
    /// Ответы, припаркованные потому, что приёмник не принял их ([`SafSinkDelivery::Undelivered`]).
    pub undelivered_results: u64,
    /// Ответы, вытесненные из очереди парковки переполнением (самые старые): потеряны, но посчитаны.
    pub parked_dropped: u64,
    /// Припаркованные ответы, которые потом дошли до приёмника.
    pub redelivered_results: u64,
    /// Просьбы открыть пикер, пока он уже открыт (двойное касание): платформа не вызывалась.
    pub already_in_flight: u64,
}

#[derive(Default)]
struct BrokerState {
    open: Option<SafPickRequest>,
    sink: Option<Arc<dyn SafResultSink>>,
    /// Ответы закрытых запросов, которые некому было отдать; самый старый — первый.
    parked: VecDeque<SafPickResult>,
    stats: SafPickerStats,
}

struct BrokerShared {
    shell: Arc<dyn SafStorageService>,
    next_id: AtomicU64,
    state: Mutex<BrokerState>,
}

/// Клон-ручка SAF-брокера между экраном (запросы) и маршрутизатором событий (ответы).
#[derive(Clone)]
pub struct SafPickerBroker {
    shared: Arc<BrokerShared>,
}

impl SafPickerBroker {
    /// Создаёт брокер поверх платформенного [`SafStorageService`].
    pub fn new(shell: Arc<dyn SafStorageService>) -> Self {
        Self {
            shared: Arc::new(BrokerShared {
                shell,
                next_id: AtomicU64::new(1),
                state: Mutex::new(BrokerState::default()),
            }),
        }
    }

    /// Подключает приёмник результатов выбора каталога (заменяет предыдущий) и сразу отдаёт ему припаркованные
    /// ответы: новый экран узнаёт о выборе, сделанном, пока прежнего экрана уже не было.
    pub fn set_sink(&self, sink: Arc<dyn SafResultSink>) {
        self.state().sink = Some(sink);
        self.redeliver_parked();
    }

    /// Строит запрос SAF-пикера с новым монотонным номером (с единицы: ноль — номер «сироты»).
    pub fn new_request(&self, initial_tree_uri: Option<String>) -> SafPickRequest {
        SafPickRequest {
            id: SafPickRequestId(self.shared.next_id.fetch_add(1, Ordering::Relaxed)),
            initial_tree_uri,
        }
    }

    /// Номер запроса, по которому системный пикер сейчас открыт (или вот-вот откроется).
    /// Маршрутизатор по нему узнаёт, что пауза Activity вызвана нашим же пикером.
    pub fn in_flight_request(&self) -> Option<SafPickRequestId> {
        self.state().open.as_ref().map(|open| open.id)
    }

    /// Ставит запрос выбора папки платформе, если пикер ещё не открыт.
    ///
    /// Замок держится и на время постановки команды: открытый запрос записывается раньше, чем платформа успеет
    /// открыть пикер и прислать паузу/ответ, — маршрутизатор не увидит «пикер открыт, а запроса нет».
    pub fn request(&self, request: SafPickRequest, acceptance: &SafPickAcceptance) -> SafRequestOutcome {
        let mut state = self.state();
        if let Some(open) = &state.open {
            let open = open.id;
            state.stats.already_in_flight += 1;
            tracing::info!(target: LOG_TARGET, open = open.0, refused = request.id.0, "SAF-пикер уже открыт: второй не открываем");
            return SafRequestOutcome::AlreadyInFlight { open };
        }
        match self.shared.shell.request_directory_tree_accepting(&request, acceptance) {
            CommandOutcome::NotAttached => SafRequestOutcome::NotAttached,
            CommandOutcome::Backpressure => SafRequestOutcome::Backpressure,
            CommandOutcome::Queued => {
                state.open = Some(request);
                SafRequestOutcome::Shown
            }
        }
    }

    /// Принимает ответ от оболочки (`ShellEvent::SafDirectoryPicked`).
    pub fn deliver_platform_result(&self, result: SafPickResult) -> SafResultDelivery {
        {
            let mut state = self.state();
            if result.id == ORPHAN_REQUEST_ID {
                state.stats.orphan_results += 1;
                tracing::warn!(target: LOG_TARGET, outcome = ?result.outcome, "ответ SAF-пикера без запроса на стороне платформы отброшен");
                return SafResultDelivery::Orphan;
            }
            let matches_open = state.open.as_ref().is_some_and(|open| open.id == result.id);
            if !matches_open {
                state.stats.stale_results += 1;
                let open = state.open.as_ref().map(|open| open.id.0);
                tracing::warn!(target: LOG_TARGET, id = result.id.0, ?open, "устаревший ответ SAF-пикера отброшен");
                return SafResultDelivery::Stale;
            }
            state.open = None;
        }
        self.dispatch_or_park(result)
    }

    /// Платформа отказалась выполнить `RequestSafDirectoryTree` (`PlatformCommandFailed`): открытый запрос
    /// закрывается ответом `Unavailable`, иначе следующий пикер не открылся бы никогда. Ответ идёт тем же путём, что
    /// и ответ платформы: приёмнику или, если отдать некому, в парковку.
    pub fn platform_refused(&self) {
        let Some(open) = self.state().open.take() else {
            return;
        };
        tracing::warn!(target: LOG_TARGET, id = open.id.0, "платформа не открыла SAF-пикер: запрос закрыт как Unavailable");
        self.dispatch_or_park(SafPickResult {
            id: open.id,
            outcome: SafPickOutcome::Unavailable,
        });
    }

    /// Повторно отдаёт приёмнику припаркованные ответы (по порядку, самый старый первым). Маршрутизатор зовёт на
    /// каждом такте: без припаркованного это один замок и проверка пустоты. Ответ, который приёмник снова не принял,
    /// и все за ним остаются в очереди до следующей попытки. Возвращает, сколько ответов приёмник принял сейчас.
    pub fn redeliver_parked(&self) -> usize {
        let (sink, mut waiting) = {
            let mut state = self.state();
            if state.parked.is_empty() {
                return 0;
            }
            let Some(sink) = state.sink.clone() else {
                return 0;
            };
            (sink, std::mem::take(&mut state.parked))
        };
        let mut accepted = 0;
        // Приёмник вызывается вне замка: он может сам обратиться к брокеру.
        while let Some(result) = waiting.pop_front() {
            if sink.deliver(result.clone()) == SafSinkDelivery::Undelivered {
                waiting.push_front(result);
                break;
            }
            accepted += 1;
        }
        let mut state = self.state();
        state.stats.redelivered_results += accepted as u64;
        if accepted > 0 {
            tracing::info!(target: LOG_TARGET, accepted, left = waiting.len(), "припаркованные ответы SAF-пикера доставлены");
        }
        // Не принятые возвращаются в начало: они старше всего, что припарковали за время попытки.
        while let Some(result) = waiting.pop_back() {
            state.parked.push_front(result);
        }
        Self::enforce_parking_limit(&mut state);
        accepted
    }

    /// Отпускает постоянное право на каталог `tree_uri` (граница к платформе; исход команды не сливается в `bool`).
    /// Замок брокера не держится: команда ставится в очередь платформы без ожидания.
    pub fn release_grant(&self, tree_uri: &str) -> CommandOutcome {
        self.shared.shell.release_persisted_grant(tree_uri)
    }

    /// Отдаёт ответ закрытого запроса приёмнику; нет приёмника или он не принял — ответ паркуется.
    fn dispatch_or_park(&self, result: SafPickResult) -> SafResultDelivery {
        let sink = self.state().sink.clone();
        let Some(sink) = sink else {
            self.park(result, ParkReason::NoSink);
            return SafResultDelivery::Parked;
        };
        // Приёмник вызывается вне замка: он может сам обратиться к брокеру.
        match sink.deliver(result.clone()) {
            SafSinkDelivery::Accepted => SafResultDelivery::Forwarded,
            SafSinkDelivery::Undelivered => {
                self.park(result, ParkReason::SinkRefused);
                SafResultDelivery::Parked
            }
        }
    }

    fn park(&self, result: SafPickResult, reason: ParkReason) {
        let mut state = self.state();
        match reason {
            ParkReason::NoSink => state.stats.results_without_sink += 1,
            ParkReason::SinkRefused => state.stats.undelivered_results += 1,
        }
        tracing::warn!(target: LOG_TARGET, id = result.id.0, ?reason, "ответ SAF-пикера некому отдать: припаркован до подключения приёмника");
        state.parked.push_back(result);
        Self::enforce_parking_limit(&mut state);
    }

    /// Держит очередь парковки в пределах [`MAX_PARKED_RESULTS`]: лишний самый старый ответ вытесняется явно.
    fn enforce_parking_limit(state: &mut BrokerState) {
        while state.parked.len() > MAX_PARKED_RESULTS {
            if let Some(dropped) = state.parked.pop_front() {
                state.stats.parked_dropped += 1;
                tracing::warn!(target: LOG_TARGET, id = dropped.id.0, outcome = ?dropped.outcome, "очередь парковки ответов SAF переполнена: самый старый ответ потерян");
            }
        }
    }

    pub fn stats(&self) -> SafPickerStats {
        self.state().stats
    }

    fn state(&self) -> MutexGuard<'_, BrokerState> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
#[path = "saf_picker_broker_tests.rs"]
mod tests;
