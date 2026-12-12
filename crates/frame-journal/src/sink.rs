//! Приёмник записей: то, что видят системы камеры.
//!
//! Инвариант 1: отдача записи никогда не ждёт, не берёт замков и не выделяет память. Это атомарная
//! проверка флага, вызов `make()` и `try_send` фиксированной структуры. Очередь полна — запись
//! выброшена, а потеря посчитана атомарным счётчиком (инвариант 3).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock};

use crate::clock::boottime_ns;
use crate::layer::{JournalLayer, LayerSet};
use crate::record::{BaseRecord, QueuedRecord, StampedRecord};

/// Общая часть приёмников и службы: флаги, очередь, счётчик потерь.
///
/// Создаётся при создании службы и живёт, пока жив хоть один приёмник, поэтому приёмники, розданные до
/// включения журнала, оживают после включения (и после выкл/вкл).
pub(crate) struct SinkShared {
    /// Журнал включён: основа пишется.
    active: AtomicBool,
    /// Включённые слои (маска [`LayerSet`]); основа здесь не числится.
    layers: AtomicU32,
    /// Записи, выброшенные приёмником; поток записи забирает число через [`Self::take_lost`].
    lost_records: AtomicU64,
    /// Очередь создаётся при первом включении журнала (выключенному журналу память под неё не нужна)
    /// и живёт столько же, сколько служба. Чтение `OnceLock` — атомарная загрузка, без замка.
    queue: OnceLock<SyncSender<StampedRecord>>,
}

impl SinkShared {
    pub(crate) fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            layers: AtomicU32::new(0),
            lost_records: AtomicU64::new(0),
            queue: OnceLock::new(),
        }
    }

    /// Подключает очередь. Вызывается один раз; повторный вызов безвреден (остаётся первая очередь).
    pub(crate) fn install_queue(&self, sender: SyncSender<StampedRecord>) {
        let _ = self.queue.set(sender);
    }

    pub(crate) fn has_queue(&self) -> bool {
        self.queue.get().is_some()
    }

    /// Применяет включённость журнала и набор слоёв. Вызывает только служба под своим замком.
    pub(crate) fn publish_state(&self, active: bool, layers: LayerSet) {
        // Слои публикуются раньше флага: приёмник, увидевший `active`, увидит и актуальные слои.
        self.layers.store(layers.bits(), Ordering::Release);
        self.active.store(active, Ordering::Release);
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn is_layer_active(&self, layer: JournalLayer) -> bool {
        self.is_active() && LayerSet::from_bits(self.layers.load(Ordering::Acquire)).contains(layer)
    }

    /// Ставит запись в очередь с меткой «сейчас». Не ждёт: полна очередь — потеря +1.
    pub(crate) fn push(&self, record: QueuedRecord) {
        let stamped = StampedRecord {
            timestamp_ns: boottime_ns(),
            record,
        };
        let accepted = match self.queue.get() {
            Some(sender) => sender.try_send(stamped).is_ok(),
            None => false,
        };
        if !accepted {
            self.lost_records.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Забирает и обнуляет счётчик потерь приёмника.
    pub(crate) fn take_lost(&self) -> u64 {
        self.lost_records.swap(0, Ordering::Relaxed)
    }
}

/// Приёмник записей журнала. Дёшево клонируется, потокобезопасен.
#[derive(Clone, Default)]
pub struct JournalSink {
    /// `None` — пустышка [`JournalSink::disabled`]: ни очереди, ни памяти.
    shared: Option<Arc<SinkShared>>,
}

impl JournalSink {
    /// Приёмник-пустышка: всегда выключен. Умолчание у всех систем, пока им не выдали настоящий.
    pub fn disabled() -> Self {
        Self { shared: None }
    }

    pub(crate) fn connected(shared: Arc<SinkShared>) -> Self {
        Self { shared: Some(shared) }
    }

    /// Журнал включён: основа пишется (и системы могут не готовить данные, если он выключен).
    pub fn is_base_active(&self) -> bool {
        self.shared.as_ref().is_some_and(|shared| shared.is_active())
    }

    /// Отдаёт запись основы. Журнал выключен — `make` НЕ вызывается (ни вычислений, ни памяти).
    pub fn emit_base(&self, make: impl FnOnce() -> BaseRecord) {
        let Some(shared) = self.shared.as_ref().filter(|shared| shared.is_active()) else {
            return;
        };
        shared.push(QueuedRecord::Base(make()));
    }

    /// Включён ли слой. Слой работает только при включённом журнале.
    pub fn is_layer_active(&self, layer: JournalLayer) -> bool {
        self.shared.as_ref().is_some_and(|shared| shared.is_layer_active(layer))
    }

    /// Отдаёт запись пробного слоя (только для тестов механизма слоёв): слой выключен — `make` не вызывается.
    #[cfg(test)]
    pub(crate) fn emit_probe(&self, make: impl FnOnce() -> crate::record::ProbeRecord) {
        use crate::record::ProbeLine;
        let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.is_layer_active(JournalLayer::Probe))
        else {
            return;
        };
        shared.push(QueuedRecord::Probe(ProbeLine::Probe(make())));
    }
}

impl std::fmt::Debug for JournalSink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JournalSink")
            .field("base_active", &self.is_base_active())
            .finish()
    }
}
