//! Исполнение эффектов выбора папки / USB OTG через системный Android SAF-пикер (`Effect::RequestSafDirectory`).

use std::collections::VecDeque;

use camera_screen::{SafPickerTarget, ScreenAction};
use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{SafPickAcceptance, SafPickRequestId, SafPickResult, SafVolumeExpectation};
use video_contract::StorageDestination;

use crate::camera_screen_input::{InputDelivery, ScreenInputInjector};
use crate::saf_picker_broker::{SafPickerBroker, SafRequestOutcome, SafResultSink, SafSinkDelivery};

const LOG_TARGET: &str = "fasticamera::saf_picker";

/// Сколько просьб «отпустить право» держится в списке повтора. Права отпускаются по одной при смене места записи,
/// поэтому очередь бывает короткой; предел нужен, чтобы список не рос, если платформа не вернётся.
const MAX_PENDING_RELEASES: usize = 8;

/// Счётчики исходов запуска системного SAF-пикера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafRequestCounters {
    pub shown: u64,
    /// Пикер уже открыт (двойное касание): второй не открывался, экрану повторён номер открытого.
    pub already_in_flight: u64,
    /// Пикер уже открыт, но не этим исполнителем (номер незнаком): экрану ответ «не отправлен».
    pub already_in_flight_unknown: u64,
    pub not_attached: u64,
    pub backpressure: u64,
    pub without_broker: u64,
    /// Отпускание права принято очередью платформы (с первой попытки или повтором).
    pub release_queued: u64,
    /// Отпускание не принято: Activity нет (просьба оставлена на повтор).
    pub release_not_attached: u64,
    /// Отпускание не принято: очередь платформы полна (просьба оставлена на повтор).
    pub release_backpressure: u64,
    /// Брокера нет: отпускать некому, просьба не повторяется.
    pub release_without_broker: u64,
    /// Просьбы, вытесненные из списка повтора переполнением (самые старые): право этого каталога осталось.
    pub release_dropped: u64,
    /// Просьбы, снятые перед повтором, потому что каталог снова стал местом записи.
    pub release_cancelled_in_use: u64,
}

/// Исполнитель просьб экрана открыть системный выбор каталога SAF.
#[derive(Default)]
pub struct SafEffects {
    broker: Option<SafPickerBroker>,
    counters: SafRequestCounters,
    /// Последний запрос, который этот исполнитель открыл: номер и цель. Нужен, чтобы на `AlreadyInFlight`
    /// снова сообщить экрану номер открытого пикера — иначе экран забыл бы его и отбросил настоящий ответ.
    last_issued: Option<(SafPickRequestId, SafPickerTarget)>,
    /// Просьбы отпустить право, которые платформа не приняла (нет Activity / очередь полна): повторяются в начале
    /// следующего `execute`. Без адресов-дублей, не длиннее [`MAX_PENDING_RELEASES`].
    pending_releases: VecDeque<String>,
}

impl SafEffects {
    pub fn new(broker: Option<SafPickerBroker>) -> Self {
        Self {
            broker,
            counters: SafRequestCounters::default(),
            last_issued: None,
            pending_releases: VecDeque::new(),
        }
    }

    pub fn counters(&self) -> SafRequestCounters {
        self.counters
    }

    /// Просьба экрана открыть пикер. `initial_tree_uri` экран берёт из текущего места записи
    /// (`reduce/settings_video.rs`): пикер открывается рядом с ним. Права каталогов платформа не трогает — их отпускает
    /// [`Self::release`] по просьбе экрана.
    pub fn request(&mut self, target: SafPickerTarget, initial_tree_uri: Option<String>) -> ScreenAction {
        let Some(broker) = &self.broker else {
            self.counters.without_broker += 1;
            tracing::warn!(target: LOG_TARGET, ?target, "брокера SAF нет: пикер каталогов недоступен");
            return ScreenAction::SafDirectoryRequestNotSent;
        };
        let acceptance = acceptance_for(target);
        let request = broker.new_request(initial_tree_uri);
        let id = request.id;
        match broker.request(request, &acceptance) {
            SafRequestOutcome::Shown => {
                self.counters.shown += 1;
                self.last_issued = Some((id, target));
                ScreenAction::SafDirectoryRequestIssued { id, target }
            }
            SafRequestOutcome::AlreadyInFlight { open } => self.already_in_flight(open, target),
            SafRequestOutcome::NotAttached => {
                self.counters.not_attached += 1;
                tracing::warn!(target: LOG_TARGET, ?target, "Activity нет: SAF-пикер не открыт");
                ScreenAction::SafDirectoryRequestNotSent
            }
            SafRequestOutcome::Backpressure => {
                self.counters.backpressure += 1;
                tracing::warn!(target: LOG_TARGET, ?target, "очередь платформы полна: SAF-пикер не открыт");
                ScreenAction::SafDirectoryRequestNotSent
            }
        }
    }

    /// Просьба экрана отпустить постоянное право на каталог (`Effect::ReleaseSafGrant`). Исхода экрану не возвращается:
    /// принято платформой — посчитано; не принято (нет Activity, очередь полна) — просьба ждёт повтора
    /// ([`Self::retry_pending_releases`]), чтобы занятая очередь не оставила право навсегда.
    pub fn release(&mut self, tree_uri: String) {
        let Some(broker) = &self.broker else {
            self.counters.release_without_broker += 1;
            tracing::warn!(target: LOG_TARGET, tree_uri, "брокера SAF нет: право на каталог не отпущено");
            return;
        };
        match broker.release_grant(&tree_uri) {
            CommandOutcome::Queued => self.counters.release_queued += 1,
            CommandOutcome::NotAttached => {
                self.counters.release_not_attached += 1;
                tracing::warn!(target: LOG_TARGET, tree_uri, "Activity нет: отпускание права SAF отложено");
                self.keep_for_retry(tree_uri);
            }
            CommandOutcome::Backpressure => {
                self.counters.release_backpressure += 1;
                tracing::warn!(target: LOG_TARGET, tree_uri, "очередь платформы полна: отпускание права SAF отложено");
                self.keep_for_retry(tree_uri);
            }
        }
    }

    /// Повторяет не принятые ранее просьбы отпустить право. `current_storage` читается только если есть что повторять
    /// (обычно список пуст, и вызов стоит одной проверки): каталог, который снова место записи, из повтора снимается —
    /// иначе повтор убил бы рабочее право заново выбранного каталога.
    pub fn retry_pending_releases(&mut self, current_storage: impl FnOnce() -> Option<StorageDestination>) {
        if self.pending_releases.is_empty() {
            return;
        }
        let Some(broker) = &self.broker else {
            return;
        };
        let current_storage = current_storage();
        let tree_in_use = current_storage.as_ref().and_then(saf_tree_of);
        let waiting = std::mem::take(&mut self.pending_releases);
        for tree_uri in waiting {
            if tree_in_use == Some(tree_uri.as_str()) {
                self.counters.release_cancelled_in_use += 1;
                tracing::info!(target: LOG_TARGET, tree_uri, "каталог снова место записи: отложенное отпускание права снято");
                continue;
            }
            match broker.release_grant(&tree_uri) {
                CommandOutcome::Queued => {
                    self.counters.release_queued += 1;
                    tracing::info!(target: LOG_TARGET, tree_uri, "отложенное отпускание права SAF принято платформой");
                }
                CommandOutcome::NotAttached | CommandOutcome::Backpressure => self.pending_releases.push_back(tree_uri),
            }
        }
    }

    /// Запоминает не принятую просьбу: без дублей и не больше [`MAX_PENDING_RELEASES`] (лишнюю самую старую
    /// вытесняет явно, с предупреждением и счётчиком).
    fn keep_for_retry(&mut self, tree_uri: String) {
        if self.pending_releases.contains(&tree_uri) {
            return;
        }
        self.pending_releases.push_back(tree_uri);
        while self.pending_releases.len() > MAX_PENDING_RELEASES {
            if let Some(dropped) = self.pending_releases.pop_front() {
                self.counters.release_dropped += 1;
                tracing::warn!(target: LOG_TARGET, tree_uri = dropped, "список повтора отпусканий SAF переполнен: самое старое потеряно");
            }
        }
    }

    /// Пикер уже открыт: экран снова получает номер и цель **открытого** запроса (а не нового касания), чтобы
    /// ждать именно его ответ. Незнакомый номер (открыт не нами) — честное «не отправлен».
    fn already_in_flight(&mut self, open: SafPickRequestId, tapped: SafPickerTarget) -> ScreenAction {
        match self.last_issued {
            Some((issued, target)) if issued == open => {
                self.counters.already_in_flight += 1;
                tracing::info!(target: LOG_TARGET, open = open.0, ?tapped, "SAF-пикер уже открыт: повторное касание без второго пикера");
                ScreenAction::SafDirectoryRequestIssued { id: open, target }
            }
            _ => {
                self.counters.already_in_flight_unknown += 1;
                tracing::warn!(target: LOG_TARGET, open = open.0, ?tapped, "SAF-пикер открыт не этим исполнителем");
                ScreenAction::SafDirectoryRequestNotSent
            }
        }
    }
}

/// Каталог SAF, на который указывает место записи (`None` — штатный `DCIM/Camera`).
fn saf_tree_of(destination: &StorageDestination) -> Option<&str> {
    match destination {
        StorageDestination::CustomSafFolder(uri) | StorageDestination::UsbOtgSaf(uri) => Some(uri.as_str()),
        StorageDestination::DefaultMediaStore => None,
    }
}

/// Условия приёма каталога для цели экрана: USB OTG проверяется на съёмность **до** постоянного разрешения.
fn acceptance_for(target: SafPickerTarget) -> SafPickAcceptance {
    let volume = match target {
        SafPickerTarget::CustomFolder => SafVolumeExpectation::AnyDirectory,
        SafPickerTarget::UsbOtg => SafVolumeExpectation::RemovableUsb,
    };
    SafPickAcceptance { volume }
}

/// Приёмник результатов SAF-брокера: отправляет `ScreenAction::SafDirectoryPicked` в канал живого экрана.
pub struct SafResultToScreen {
    injector: ScreenInputInjector,
}

impl SafResultToScreen {
    pub fn new(injector: ScreenInputInjector) -> Self {
        Self { injector }
    }
}

impl SafResultSink for SafResultToScreen {
    /// Принят — значит лежит в канале экрана. Переполнение очереди и «экрана уже нет» — `Undelivered`: брокер
    /// припаркует ответ и отдаст его позже (экран перечитает канал / появится новый экран). Журнал здесь тихий
    /// (`debug`): повторы идут каждый такт маршрутизатора, а громкое предупреждение даёт брокер при парковке.
    fn deliver(&self, result: SafPickResult) -> SafSinkDelivery {
        let id = result.id;
        match self.injector.inject(ScreenAction::SafDirectoryPicked(result)) {
            InputDelivery::Queued => SafSinkDelivery::Accepted,
            InputDelivery::Overflowed => {
                tracing::debug!(target: LOG_TARGET, id = id.0, "очередь экрана полна: ответ SAF не принят");
                SafSinkDelivery::Undelivered
            }
            InputDelivery::ReceiverGone => {
                tracing::debug!(target: LOG_TARGET, id = id.0, "экрана уже нет: ответ SAF не принят");
                SafSinkDelivery::Undelivered
            }
        }
    }
}

#[cfg(test)]
#[path = "camera_screen_saf_effects_tests.rs"]
mod tests;
