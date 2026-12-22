//! Приёмник записей: то, что видят системы камеры.
//!
//! Инвариант 1: отдача записи никогда не ждёт (кроме пошагового прогона на ПК, см. ниже), не берёт замков и не
//! выделяет память. Это атомарная
//! проверка флага, вызов `make()` и `try_send` фиксированной структуры. Очередь полна — запись
//! выброшена, а потеря посчитана атомарным счётчиком (инвариант 3).
//!
//! У приёмника пять полос: основная очередь (записи основы и слоёв, маленькие), полоса сводок шейдера (записи по
//! ≈ 48 КБ под сетку 32×32), полоса слоя `stabilization` (записи до ≈ 2,4 КБ), полоса `processing` слоёв `denoise`
//! и `processing_zoom` (записи порядка килобайта) и полоса `three_a` слоёв `exposure`, `white`, `focus` (записи до
//! ≈ 300 байт). Все — `std::sync::mpsc::sync_channel`: он выделяет все места заранее при создании,
//! поэтому `try_send` — это копирование памяти без аллокации, а замок берётся, только если получатель уснул
//! на этом канале, чего поток записи не делает (он лишь опрашивает `try_recv`).
//!
//! Единственное исключение — пошаговый прогон (`sim-10`): там журнал обязан совпадать от прогона к прогону, а потеря
//! зависит от того, успел ли поток записи. Служба, собранная с [`crate::JournalService::with_producers_waiting_for_room`],
//! заставляет отправителя дождаться места. Телефон этого не включает.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{SendError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::attribution::{Attribution, RecordOrigin};
use crate::clock::{JournalClock, boottime_ns};
use crate::file_epoch::{FileEpochCounter, JournalFileEpoch};
use crate::layer::{JournalLayer, LayerSet, WarpGridDetail};
use crate::loss::{AtomicLossTally, LossTally};
use crate::ordinal::{JournalOrdinal, OrdinalCounter};
use crate::record::{
    AttributedRecord, BaseRecord, DenoiseRecord, ExposureRecord, FocusRecord, InputKind, ProcessingLaneRecord,
    ProcessingRecordError, ProcessingZoomRecord, QueuedRecord, SettingChangeEntry, SettingsChangeRecord,
    SpeedEncoderRecord, StabConfigRecord, StabRecordError, StabilizationRecord, StampedLaneRecord, StampedProcessing,
    StampedRecord, StampedStabilization, StampedThreeA, ThreeARecord, ThreeARecordError, WhiteRecord,
};
use crate::summary::{JournalSummaryGrid, ShaderSummaryRecord, StampedSummary, SummaryShapeError};

/// Отправляющие концы всех полос. Создаются вместе, чтобы приёмник не видел «полосу без пары».
pub(crate) struct SinkLanes {
    pub records: SyncSender<StampedRecord>,
    pub summaries: SyncSender<StampedSummary>,
    pub stabilization: SyncSender<StampedStabilization>,
    pub processing: SyncSender<StampedProcessing>,
    pub three_a: SyncSender<StampedThreeA>,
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
    /// Сквозной номер записи `n` (E134): один счётчик на все полосы, не сбрасывается между файлами журнала.
    ordinals: OrdinalCounter,
    /// Записи, выброшенные приёмником; поток записи забирает учёт через [`Self::take_lost`]. Потерянная запись
    /// называет себя (E139): номер `n` и ключ кадра попадают в событие `journal_records_lost`.
    lost_records: AtomicLossTally,
    /// Сводки, выброшенные приёмником (полоса полна или форма неверна); забирает [`Self::take_lost_summaries`].
    lost_summaries: AtomicLossTally,
    /// Неверная форма сводки уже попала в лог (чтобы ошибка стадии не засыпала лог сто раз в секунду).
    malformed_summary_logged: AtomicBool,
    /// Записи слоя `stabilization`, выброшенные приёмником (полоса полна или запись не собрана);
    /// забирает [`Self::take_lost_stabilization`].
    lost_stabilization: AtomicLossTally,
    /// Ошибка сборки записи слоя `stabilization` уже попала в лог.
    malformed_stabilization_logged: AtomicBool,
    /// Записи полосы `processing`, выброшенные приёмником (полоса полна или запись не собрана); забирает
    /// [`Self::take_lost_processing`].
    lost_processing: AtomicLossTally,
    /// Ошибка сборки записи полосы `processing` уже попала в лог.
    malformed_processing_logged: AtomicBool,
    /// Записи полосы `three_a`, выброшенные приёмником (полоса полна или запись не собрана); забирает
    /// [`Self::take_lost_three_a`].
    lost_three_a: AtomicLossTally,
    /// Ошибка сборки записи полосы `three_a` уже попала в лог.
    malformed_three_a_logged: AtomicBool,
    /// Полная сетка искажения стабилизатора (FR30) включена на эту запись; читается без замка.
    full_warp_grid: AtomicBool,
    /// Полная полоса не теряет запись, а задерживает отправителя (пошаговый прогон). Читается только на полной полосе.
    wait_for_room: AtomicBool,
    /// Отметки происхождения следующих записей-входов (прогоны на ПК); пока их нет — замка не берут.
    attribution: Attribution,
    /// Правки настроек агента поверх записанных (прогон на ПК): называются в начале каждого файла журнала.
    agent_settings: Mutex<Vec<SettingChangeEntry>>,
    /// Часы меток, заданные при сборке службы; пусто — настоящие часы устройства. Чтение `OnceLock` — атомарная
    /// загрузка без замка, а приёмники, розданные раньше задания часов, видят те же часы, что и служба.
    clock: OnceLock<Arc<dyn JournalClock>>,
    /// Сколько файлов записи служба открыла; продюсеры читают номер без замка ([`JournalSink::file_epoch`]).
    file_epoch: FileEpochCounter,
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
            ordinals: OrdinalCounter::new(),
            lost_records: AtomicLossTally::new(),
            lost_summaries: AtomicLossTally::new(),
            malformed_summary_logged: AtomicBool::new(false),
            lost_stabilization: AtomicLossTally::new(),
            malformed_stabilization_logged: AtomicBool::new(false),
            lost_processing: AtomicLossTally::new(),
            malformed_processing_logged: AtomicBool::new(false),
            lost_three_a: AtomicLossTally::new(),
            malformed_three_a_logged: AtomicBool::new(false),
            full_warp_grid: AtomicBool::new(false),
            wait_for_room: AtomicBool::new(false),
            attribution: Attribution::default(),
            agent_settings: Mutex::new(Vec::new()),
            clock: OnceLock::new(),
            file_epoch: FileEpochCounter::default(),
            lanes: OnceLock::new(),
        }
    }

    /// Запись основы для очереди: с происхождением, если её вход кто-то заранее назвал своим. Без отметок (всегда на
    /// телефоне) это одна атомарная проверка.
    fn attributed(&self, record: BaseRecord) -> QueuedRecord {
        if !self.attribution.is_armed() {
            return QueuedRecord::Base(record);
        }
        let origin = record
            .new_input_kind()
            .and_then(|kind| self.attribution.claim(kind, self.now_ns()));
        match origin {
            Some(origin) => QueuedRecord::Attributed(Box::new(AttributedRecord { origin, record })),
            None => QueuedRecord::Base(record),
        }
    }

    /// С этого момента на полной полосе отправитель ждёт места, а не теряет запись.
    pub(crate) fn make_producers_wait_for_room(&self) {
        self.wait_for_room.store(true, Ordering::Relaxed);
    }

    /// Задаёт часы меток. Один раз при сборке службы: повторная смена разорвала бы шкалу внутри журнала, поэтому
    /// вторые часы отвергаются (остаются первые) и это видно в логе.
    pub(crate) fn set_clock(&self, clock: Arc<dyn JournalClock>) {
        if self.clock.set(clock).is_err() {
            tracing::error!("frame-journal: the journal clock is already set, the second one is ignored");
        }
    }

    /// Метка «сейчас» на шкале BOOTTIME, нс, по часам службы. Не ждёт и не выделяет память.
    pub(crate) fn now_ns(&self) -> u64 {
        self.clock.get().map_or_else(boottime_ns, |clock| clock.boottime_ns())
    }

    /// Подключает полосы. Вызывается один раз; повторный вызов безвреден (остаются первые полосы).
    pub(crate) fn install_lanes(&self, lanes: SinkLanes) {
        let _ = self.lanes.set(lanes);
    }

    pub(crate) fn has_lanes(&self) -> bool {
        self.lanes.get().is_some()
    }

    /// Применяет включённость журнала, набор слоёв, сетку зон и подробность сетки стабилизатора. Вызывает только
    /// служба под своим замком.
    pub(crate) fn publish_state(
        &self,
        active: bool,
        layers: LayerSet,
        summary_grid: JournalSummaryGrid,
        warp_grid: WarpGridDetail,
    ) {
        // Слои и сетки публикуются раньше флага: приёмник, увидевший `active`, увидит и актуальные значения.
        self.layers.store(layers.bits(), Ordering::Release);
        self.summary_grid.store(summary_grid.pack(), Ordering::Release);
        self.full_warp_grid.store(warp_grid.is_full(), Ordering::Release);
        self.active.store(active, Ordering::Release);
    }

    /// Служба открыла файл записи (поток записи уже отрезал предысторию): продюсеры увидят другой номер файла.
    pub(crate) fn note_file_started(&self) {
        self.file_epoch.note_file_started();
        // Правка агента, поданная до открытия файла, уже не повторится сама: называем её в новом файле.
        let changes = self
            .agent_settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !changes.is_empty() && self.is_active() {
            self.push(QueuedRecord::Attributed(Box::new(AttributedRecord {
                origin: RecordOrigin::Agent,
                record: BaseRecord::SettingsChange(Box::new(SettingsChangeRecord { changes })),
            })));
        }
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

    /// Полная сетка включена: журнал активен, слой `stabilization` включён И подробность — «полная».
    pub(crate) fn is_full_warp_grid(&self) -> bool {
        self.is_layer_active(JournalLayer::Stabilization) && self.full_warp_grid.load(Ordering::Acquire)
    }

    /// Следующий сквозной номер записи. Номер берёт приёмник в момент постановки в очередь (вместе с меткой времени) и
    /// поток записи для собственных событий журнала.
    pub(crate) fn next_ordinal(&self) -> JournalOrdinal {
        self.ordinals.take_next()
    }

    /// Ставит запись в очередь с меткой «сейчас» и новым номером. Не ждёт: полна очередь — потеря, названная номером
    /// и ключом кадра.
    pub(crate) fn push(&self, record: QueuedRecord) {
        let stamped = StampedRecord {
            timestamp_ns: self.now_ns(),
            ordinal: self.next_ordinal(),
            record,
        };
        self.send_to_lane(
            self.lanes.get().map(|lanes| &lanes.records),
            stamped,
            &self.lost_records,
        );
    }

    /// Ставит сводку на полосу сводок с меткой «сейчас». Не ждёт: полна полоса — потеря сводки.
    pub(crate) fn push_summary(&self, record: ShaderSummaryRecord) {
        let stamped = StampedSummary {
            timestamp_ns: self.now_ns(),
            ordinal: self.next_ordinal(),
            record,
        };
        self.send_to_lane(
            self.lanes.get().map(|lanes| &lanes.summaries),
            stamped,
            &self.lost_summaries,
        );
    }

    /// Ставит запись на широкую полосу слоя `stabilization` с меткой «сейчас». Не ждёт: полна полоса — потеря.
    pub(crate) fn push_stabilization(&self, record: StabilizationRecord) {
        let stamped = StampedStabilization {
            timestamp_ns: self.now_ns(),
            ordinal: self.next_ordinal(),
            record,
        };
        self.send_to_lane(
            self.lanes.get().map(|lanes| &lanes.stabilization),
            stamped,
            &self.lost_stabilization,
        );
    }

    /// Ставит запись на полосу `processing` с меткой «сейчас». Не ждёт: полна полоса — потеря.
    pub(crate) fn push_processing(&self, record: ProcessingLaneRecord) {
        let stamped = StampedProcessing {
            timestamp_ns: self.now_ns(),
            ordinal: self.next_ordinal(),
            record,
        };
        self.send_to_lane(
            self.lanes.get().map(|lanes| &lanes.processing),
            stamped,
            &self.lost_processing,
        );
    }

    /// Ставит запись на полосу `three_a` с меткой «сейчас». Не ждёт: полна полоса — потеря.
    pub(crate) fn push_three_a(&self, record: ThreeARecord) {
        let stamped = StampedThreeA {
            timestamp_ns: self.now_ns(),
            ordinal: self.next_ordinal(),
            record,
        };
        self.send_to_lane(
            self.lanes.get().map(|lanes| &lanes.three_a),
            stamped,
            &self.lost_three_a,
        );
    }

    /// Общая отправка на полосу. Полосы нет (журнал ещё не включали) или она полна (и ждать места не велено) — запись
    /// возвращается из отказавшей очереди целиком, и потеря записывается вместе с её номером и ключом кадра (E139): ни замка, ни лишнего копирования
    /// на успешном пути.
    fn send_to_lane<T: StampedLaneRecord>(&self, lane: Option<&SyncSender<T>>, stamped: T, losses: &AtomicLossTally) {
        let rejected = match lane {
            Some(sender) => match sender.try_send(stamped) {
                Ok(()) => return,
                // Поток записи освобождает место на каждом такте; если он умер, `send` вернёт запись.
                Err(TrySendError::Full(stamped)) if self.wait_for_room.load(Ordering::Relaxed) => {
                    match sender.send(stamped) {
                        Ok(()) => return,
                        Err(SendError(stamped)) => stamped,
                    }
                }
                Err(TrySendError::Full(stamped) | TrySendError::Disconnected(stamped)) => stamped,
            },
            None => stamped,
        };
        losses.note_lost_record(rejected.ordinal(), rejected.frame_key());
    }

    /// Запись полосы `three_a` не собрана (имя источника длиннее ёмкости, поправок больше ёмкости): это ошибка
    /// продюсера, а не нагрузка. Запись считается потерянной (видно в итоге журнала), причина один раз попадает в лог.
    pub(crate) fn note_malformed_three_a(&self, error: ThreeARecordError) {
        self.lost_three_a.note_unbuilt_record();
        if !self.malformed_three_a_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(%error, "frame-journal: a three_a-lane record cannot be built and is dropped");
        }
    }

    /// Запись полосы `processing` не собрана (плиток больше ёмкости, длинный идентификатор камеры): это ошибка
    /// продюсера, а не нагрузка. Запись считается потерянной (видно в итоге журнала), причина один раз попадает в лог.
    pub(crate) fn note_malformed_processing(&self, error: ProcessingRecordError) {
        self.lost_processing.note_unbuilt_record();
        if !self.malformed_processing_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(%error, "frame-journal: a processing-lane record cannot be built and is dropped");
        }
    }

    /// Запись слоя `stabilization` не собрана (сетка не влезла, текст длиннее ёмкости…): это ошибка продюсера, а не
    /// нагрузка. Запись считается потерянной (видно в итоге журнала), причина один раз попадает в лог.
    pub(crate) fn note_malformed_stabilization(&self, error: StabRecordError) {
        self.lost_stabilization.note_unbuilt_record();
        if !self.malformed_stabilization_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(%error, "frame-journal: a stabilization record cannot be built and is dropped");
        }
    }

    /// Сводка собрана с неверной формой: это ошибка стадии, а не нагрузка. Сводка считается потерянной (видно в
    /// итоге журнала), а причина один раз попадает в лог.
    pub(crate) fn note_malformed_summary(&self, error: SummaryShapeError) {
        self.lost_summaries.note_unbuilt_record();
        if !self.malformed_summary_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(%error, "frame-journal: shader summary has a malformed shape and is dropped");
        }
    }

    /// Забирает и обнуляет учёт потерь основной очереди.
    pub(crate) fn take_lost(&self) -> LossTally {
        self.lost_records.take()
    }

    /// Забирает и обнуляет учёт потерь полосы сводок.
    pub(crate) fn take_lost_summaries(&self) -> LossTally {
        self.lost_summaries.take()
    }

    /// Забирает и обнуляет учёт потерь полосы слоя `stabilization`.
    pub(crate) fn take_lost_stabilization(&self) -> LossTally {
        self.lost_stabilization.take()
    }

    /// Забирает и обнуляет учёт потерь полосы `processing`.
    pub(crate) fn take_lost_processing(&self) -> LossTally {
        self.lost_processing.take()
    }

    /// Забирает и обнуляет учёт потерь полосы `three_a`.
    pub(crate) fn take_lost_three_a(&self) -> LossTally {
        self.lost_three_a.take()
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
        shared.push(shared.attributed(make()));
    }

    /// Действующие правки настроек агента (весь список, прежний заменяется): каждый следующий файл журнала начинается
    /// записью `settings_change` с `origin: agent`. Саму правку в момент подачи пишет лента настроек, когда заметит её.
    pub fn declare_agent_settings(&self, changes: Vec<SettingChangeEntry>) {
        if let Some(shared) = self.shared.as_ref() {
            *shared.agent_settings.lock().unwrap_or_else(PoisonError::into_inner) = changes;
        }
    }

    /// Следующая новая запись-вход вида `kind`, отданная не позже чем через `valid_for` по часам журнала, получит поле
    /// `origin`. Зовёт тот, кто подаёт действие вместо человека (инструмент прогона), перед подачей.
    pub fn attribute_next_input(&self, kind: InputKind, origin: RecordOrigin, valid_for: Duration) {
        let Some(shared) = self.shared.as_ref() else {
            return;
        };
        let valid_ns = u64::try_from(valid_for.as_nanos()).unwrap_or(u64::MAX);
        shared
            .attribution
            .expect(kind, origin, shared.now_ns().saturating_add(valid_ns));
    }

    /// Включён ли слой. Слой работает только при включённом журнале.
    pub fn is_layer_active(&self, layer: JournalLayer) -> bool {
        self.shared.as_ref().is_some_and(|shared| shared.is_layer_active(layer))
    }

    /// Номер файла журнала: меняется, когда служба открыла новый файл записи (отказ `begin_recording` и конец записи
    /// номер не меняют). Продюсер, который пишет своё состояние только при изменении, сравнивает номер с запомненным на
    /// каждом кадре и при отличии повторяет полное состояние: запись, отданная после того, как номер замечен, попадёт
    /// в новый файл (см. [`JournalFileEpoch`]). Одна атомарная загрузка, без замка и памяти; у приёмника-пустышки номер
    /// постоянный.
    pub fn file_epoch(&self) -> JournalFileEpoch {
        self.shared
            .as_ref()
            .map_or(JournalFileEpoch::default(), |shared| shared.file_epoch.current())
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

    /// Отдаёт запись слоя «Denoise & Motion» по полосе `processing`. Слой (или журнал) выключен — `make` НЕ вызывается
    /// (ни вычислений, ни копирования записи). Запись, которую не удалось собрать (плиток больше ёмкости), не молчит:
    /// она считается потерянной на полосе `processing` и один раз попадает в лог.
    pub fn emit_denoise(&self, make: impl FnOnce() -> Result<DenoiseRecord, ProcessingRecordError>) {
        let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.is_layer_active(JournalLayer::Denoise))
        else {
            return;
        };
        match make() {
            Ok(record) => shared.push_processing(ProcessingLaneRecord::Denoise(record)),
            Err(error) => shared.note_malformed_processing(error),
        }
    }

    /// Отдаёт запись слоя «Обработка и зум» (параметры ISP, план зума, смена потока) по полосе `processing`. Слой (или
    /// журнал) выключен — `make` НЕ вызывается. Сводки шейдеров этого слоя идут отдельным методом
    /// [`Self::emit_shader_summary`]. Ошибка сборки — как у [`Self::emit_denoise`].
    pub fn emit_processing_zoom(&self, make: impl FnOnce() -> Result<ProcessingZoomRecord, ProcessingRecordError>) {
        let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.is_layer_active(JournalLayer::ProcessingZoom))
        else {
            return;
        };
        match make() {
            Ok(record) => shared.push_processing(ProcessingLaneRecord::ProcessingZoom(record)),
            Err(error) => shared.note_malformed_processing(error),
        }
    }

    /// Отдаёт запись слоя «Exposure» по полосе `three_a`. Слой (или журнал) выключен — `make` НЕ вызывается (ни
    /// вычислений, ни копирования записи). Запись, которую не удалось собрать (поправок больше ёмкости), не молчит: она
    /// считается потерянной на полосе `three_a` и один раз попадает в лог. Плитки замера (`ae_tiles`) идут не здесь, а
    /// по полосе сводок: [`Self::emit_shader_summary`] со слоем [`JournalLayer::Exposure`].
    pub fn emit_exposure(&self, make: impl FnOnce() -> Result<ExposureRecord, ThreeARecordError>) {
        self.emit_three_a(JournalLayer::Exposure, || make().map(ThreeARecord::from));
    }

    /// Отдаёт запись слоя «White Balance» по полосе `three_a`. Слой (или журнал) выключен — `make` НЕ вызывается.
    /// Ошибка сборки (имя источника длиннее ёмкости) — как у [`Self::emit_exposure`].
    pub fn emit_white(&self, make: impl FnOnce() -> Result<WhiteRecord, ThreeARecordError>) {
        self.emit_three_a(JournalLayer::White, || make().map(ThreeARecord::from));
    }

    /// Отдаёт запись слоя «Focus» по полосе `three_a`. Слой (или журнал) выключен — `make` НЕ вызывается. Ошибка
    /// сборки — как у [`Self::emit_exposure`].
    pub fn emit_focus(&self, make: impl FnOnce() -> Result<FocusRecord, ThreeARecordError>) {
        self.emit_three_a(JournalLayer::Focus, || make().map(ThreeARecord::from));
    }

    /// Общая отдача на полосу `three_a`: проверка слоя и учёт ошибки сборки в одном месте.
    fn emit_three_a(&self, layer: JournalLayer, make: impl FnOnce() -> Result<ThreeARecord, ThreeARecordError>) {
        let Some(shared) = self.shared.as_ref().filter(|shared| shared.is_layer_active(layer)) else {
            return;
        };
        match make() {
            Ok(record) => shared.push_three_a(record),
            Err(error) => shared.note_malformed_three_a(error),
        }
    }

    /// Полная сетка искажения стабилизатора (FR30) запрошена на эту запись: журнал активен, слой `stabilization`
    /// включён И желание владельца — «полная сетка». Продюсер спрашивает это ДО того, как считывать сетку для
    /// журнала: ложь — работа не нужна. Фиксируется на старте записи так же, как набор слоёв.
    pub fn wants_full_warp_grid(&self) -> bool {
        self.shared.as_ref().is_some_and(|shared| shared.is_full_warp_grid())
    }

    /// Отдаёт горячую запись слоя `stabilization` по широкой полосе. Слой (или журнал) выключен — `make` НЕ
    /// вызывается (ни вычислений, ни копирования записи). Запись, которую не удалось собрать (сетка крупнее
    /// ёмкости, слишком длинный идентификатор камеры), не молчит: она считается потерянной и один раз попадает в
    /// лог. Полная сетка (`stab_grid`) без запрошенной полной сетки отбрасывается: журнал не растёт сверх желания.
    pub fn emit_stabilization(&self, make: impl FnOnce() -> Result<StabilizationRecord, StabRecordError>) {
        let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.is_layer_active(JournalLayer::Stabilization))
        else {
            return;
        };
        match make() {
            Ok(record) if record.is_full_grid() && !shared.is_full_warp_grid() => {}
            Ok(record) => shared.push_stabilization(record),
            Err(error) => shared.note_malformed_stabilization(error),
        }
    }

    /// Отдаёт редкую запись `stab_config` по основной очереди (в ней есть куча, на широкую полосу она не едет).
    /// Слой выключен — `make` НЕ вызывается. Ошибка сборки (настройки не объект) — как у [`Self::emit_stabilization`].
    pub fn emit_stabilization_config(&self, make: impl FnOnce() -> Result<StabConfigRecord, StabRecordError>) {
        let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.is_layer_active(JournalLayer::Stabilization))
        else {
            return;
        };
        match make() {
            Ok(record) => shared.push(record.into()),
            Err(error) => shared.note_malformed_stabilization(error),
        }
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
