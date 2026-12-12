//! Приёмник записей: то, что видят системы камеры.
//!
//! Инвариант 1: отдача записи никогда не ждёт, не берёт замков и не выделяет память. Это атомарная
//! проверка флага, вызов `make()` и `try_send` фиксированной структуры. Очередь полна — запись
//! выброшена, а потеря посчитана атомарным счётчиком (инвариант 3).
//!
//! У приёмника две полосы: основная очередь (записи основы и слоёв, маленькие) и полоса сводок шейдера
//! (записи по ≈ 12 КБ). Обе — `std::sync::mpsc::sync_channel`: он выделяет все места заранее при создании,
//! поэтому `try_send` — это копирование памяти без аллокации, а замок берётся, только если получатель уснул
//! на этом канале, чего поток записи не делает (он лишь опрашивает `try_recv`).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock};

use crate::clock::boottime_ns;
use crate::layer::{JournalLayer, LayerSet};
use crate::record::{BaseRecord, QueuedRecord, SpeedEncoderRecord, StampedRecord};
use crate::summary::{JournalSummaryGrid, ShaderSummaryRecord, StampedSummary, SummaryShapeError};

/// Отправляющие концы обеих полос. Создаются вместе, чтобы приёмник не видел «полосу без пары».
pub(crate) struct SinkLanes {
    pub records: SyncSender<StampedRecord>,
    pub summaries: SyncSender<StampedSummary>,
}

/// Общая часть приёмников и службы: флаги, очередь, счётчик потерь.
///
/// Создаётся при создании службы и живёт, пока жив хоть один приёмник, поэтому приёмники, розданные до
/// включения журнала, оживают после включения (и после выкл/вкл).
pub(crate) struct SinkShared {
    /// Журнал включён: основа пишется.
    active: AtomicBool,
    /// Включённые слои (маска [`LayerSet`]); основа здесь не числится.
    layers: AtomicU32,
    /// Сетка зон сводок, упакованная [`JournalSummaryGrid::pack`]; читается без замка.
    summary_grid: AtomicU32,
    /// Записи, выброшенные приёмником; поток записи забирает число через [`Self::take_lost`].
    lost_records: AtomicU64,
    /// Сводки, выброшенные приёмником (полоса полна или форма неверна); забирает [`Self::take_lost_summaries`].
    lost_summaries: AtomicU64,
    /// Неверная форма сводки уже попала в лог (чтобы ошибка стадии не засыпала лог сто раз в секунду).
    malformed_summary_logged: AtomicBool,
    /// Полосы создаются при первом включении журнала (выключенному журналу память под них не нужна)
    /// и живут столько же, сколько служба. Чтение `OnceLock` — атомарная загрузка, без замка.
    lanes: OnceLock<SinkLanes>,
}

impl SinkShared {
    pub(crate) fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            layers: AtomicU32::new(0),
            summary_grid: AtomicU32::new(JournalSummaryGrid::DEFAULT.pack()),
            lost_records: AtomicU64::new(0),
            lost_summaries: AtomicU64::new(0),
            malformed_summary_logged: AtomicBool::new(false),
            lanes: OnceLock::new(),
        }
    }

    /// Подключает полосы. Вызывается один раз; повторный вызов безвреден (остаются первые полосы).
    pub(crate) fn install_lanes(&self, lanes: SinkLanes) {
        let _ = self.lanes.set(lanes);
    }

    pub(crate) fn has_lanes(&self) -> bool {
        self.lanes.get().is_some()
    }

    /// Применяет включённость журнала, набор слоёв и сетку зон. Вызывает только служба под своим замком.
    pub(crate) fn publish_state(&self, active: bool, layers: LayerSet, summary_grid: JournalSummaryGrid) {
        // Слои и сетка публикуются раньше флага: приёмник, увидевший `active`, увидит и актуальные значения.
        self.layers.store(layers.bits(), Ordering::Release);
        self.summary_grid.store(summary_grid.pack(), Ordering::Release);
        self.active.store(active, Ordering::Release);
    }

    pub(crate) fn summary_grid(&self) -> JournalSummaryGrid {
        JournalSummaryGrid::unpack(self.summary_grid.load(Ordering::Acquire))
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
        let accepted = match self.lanes.get() {
            Some(lanes) => lanes.records.try_send(stamped).is_ok(),
            None => false,
        };
        if !accepted {
            self.lost_records.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ставит сводку на полосу сводок с меткой «сейчас». Не ждёт: полна полоса — потеря сводки +1.
    pub(crate) fn push_summary(&self, record: ShaderSummaryRecord) {
        let stamped = StampedSummary {
            timestamp_ns: boottime_ns(),
            record,
        };
        let accepted = match self.lanes.get() {
            Some(lanes) => lanes.summaries.try_send(stamped).is_ok(),
            None => false,
        };
        if !accepted {
            self.lost_summaries.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Сводка собрана с неверной формой: это ошибка стадии, а не нагрузка. Сводка считается потерянной (видно в
    /// итоге журнала), а причина один раз попадает в лог.
    pub(crate) fn note_malformed_summary(&self, error: SummaryShapeError) {
        self.lost_summaries.fetch_add(1, Ordering::Relaxed);
        if !self.malformed_summary_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(%error, "frame-journal: shader summary has a malformed shape and is dropped");
        }
    }

    /// Забирает и обнуляет счётчик потерь основной очереди.
    pub(crate) fn take_lost(&self) -> u64 {
        self.lost_records.swap(0, Ordering::Relaxed)
    }

    /// Забирает и обнуляет счётчик потерь полосы сводок.
    pub(crate) fn take_lost_summaries(&self) -> u64 {
        self.lost_summaries.swap(0, Ordering::Relaxed)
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

    /// Сетка зон сводок, действующая в текущей (или ближайшей) записи. Читается без замка; фиксируется на
    /// старте записи так же, как набор слоёв. У приёмника-пустышки — сетка по умолчанию.
    pub fn summary_grid(&self) -> JournalSummaryGrid {
        self.shared
            .as_ref()
            .map_or(JournalSummaryGrid::DEFAULT, |shared| shared.summary_grid())
    }

    /// Отдаёт сводку шейдера слоя `layer`. Слой выключен или журнал выключен — `make` НЕ вызывается (ни
    /// вычислений, ни копирования 12 КБ). Неверная форма сводки не молчит: запись считается потерянной и один
    /// раз попадает в лог.
    pub fn emit_shader_summary(
        &self,
        layer: JournalLayer,
        make: impl FnOnce() -> Result<ShaderSummaryRecord, SummaryShapeError>,
    ) {
        let Some(shared) = self.shared.as_ref().filter(|shared| shared.is_layer_active(layer)) else {
            return;
        };
        match make() {
            Ok(record) => shared.push_summary(record),
            Err(error) => shared.note_malformed_summary(error),
        }
    }

    /// Отдаёт запись слоя «Скорость и кодер». Слой (или журнал) выключен — `make` НЕ вызывается (ни вычислений,
    /// ни копирования записи).
    pub fn emit_speed_encoder(&self, make: impl FnOnce() -> SpeedEncoderRecord) {
        let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.is_layer_active(JournalLayer::SpeedEncoder))
        else {
            return;
        };
        shared.push(QueuedRecord::SpeedEncoder(make()));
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
