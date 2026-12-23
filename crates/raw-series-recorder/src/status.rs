//! Состояние сцены для экрана и сценария: снимок, который читают без ожидания.
//!
//! Пишут потоки рекордера (атомарные счётчики, без замков на горячем пути), читает ручка приложения
//! ([`SceneSnapshot`]). Экран только показывает то, что здесь сказано: фазу, полезный остаток, причину конца.

use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use raw_series::scene::{SceneCapacity, SceneEnding, SceneFrameRef, SceneStream};

use crate::end_latch::EndLatch;
use crate::gate::{GateStatus, SceneGate};
use crate::limits::{WarmUpProgress, useful_remaining};

/// Метка «ещё нет» в атомарной метке сенсора.
const NO_TIMESTAMP: i64 = i64::MIN;

/// Фаза сцены глазами экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScenePhase {
    /// Всё готово, ждём границу: S не предложен, предложен или отказан (см. [`SceneSnapshot::gate`]).
    AwaitingGate,
    /// Сцена идёт, разгон ещё не кончился: «сцена не готова». `remaining` — сколько разгона осталось
    /// по меткам сенсора записанных кадров.
    WarmingUp { remaining: Duration },
    /// Разгон кончился: идёт полезная часть.
    Recording,
    /// Запись на паузе (кадры не пишутся).
    Paused,
    /// Сцена кончилась; причина — [`SceneSnapshot::ending`]. Закрытие сцены делает приложение (`stop`).
    Ended,
}

/// Сколько записано по одному потоку.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamTotals {
    pub frames_written: u64,
    /// Размер записей кадров (с добивкой до блока), байты.
    pub bytes_written: u64,
}

/// Счётчики случаев, которые сцену не кончают, но о которых нельзя молчать.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecorderCounters {
    /// Кадры, записанные без полного ответа камеры (камера не прислала пару или копия выключена).
    pub frames_without_full_result: u64,
    /// Кадры в полёте в момент паузы: стадия записи их выбросила.
    pub frames_dropped_while_paused: u64,
    /// Кадры, которые телефон обработал, а в очереди рекордера они лежали при смене потока: в сцене их нет.
    pub frames_discarded_on_stream_change: u64,
    /// Сколько раз поток сменился (новый сегмент с новым паспортом).
    pub stream_changes: u64,
    /// Ячейки кадров, выделенные заново при смене потока: новая раскладка не поместилась в прежнюю память. Обычно 0;
    /// каждая такая ячейка удорожает копию кадра посреди сцены на десятки миллисекунд.
    pub staging_cells_reallocated: u64,
    /// Показания датчиков, отвергнутые писателем (метки не по порядку, не то число значений).
    pub sensor_samples_rejected: u64,
    /// Элементы звука, отвергнутые писателем (длина не по формату, блок до объявления формата).
    pub audio_items_rejected: u64,
    /// Строки описи памяти, отвергнутые писателем (владелец уже записан).
    pub memory_rows_rejected: u64,
}

/// Снимок состояния сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneSnapshot {
    pub phase: ScenePhase,
    pub gate: GateStatus,
    pub main: StreamTotals,
    /// Вторая камера; `None` — потока нет.
    pub secondary: Option<StreamTotals>,
    /// Предел и занятость объёма кадров.
    pub capacity: SceneCapacity,
    /// Полезный остаток по объёму и скорости потоков; `None` — скорость неизвестна.
    pub useful_remaining: Option<Duration>,
    /// Кадр, на котором кончился разгон; `None` — ещё не кончился.
    pub warm_up_end: Option<SceneFrameRef>,
    /// Причина конца; `None` — сцена идёт.
    pub ending: Option<SceneEnding>,
    pub counters: RecorderCounters,
}

#[derive(Debug, Default)]
struct StreamCells {
    frames: AtomicU64,
    bytes: AtomicU64,
}

impl StreamCells {
    fn totals(&self) -> StreamTotals {
        StreamTotals {
            frames_written: self.frames.load(Ordering::Acquire),
            bytes_written: self.bytes.load(Ordering::Acquire),
        }
    }
}

/// Живые счётчики; общий для потоков рекордера.
#[derive(Debug, Default)]
struct CounterCells {
    frames_without_full_result: AtomicU64,
    frames_dropped_while_paused: AtomicU64,
    frames_discarded_on_stream_change: AtomicU64,
    stream_changes: AtomicU64,
    staging_cells_reallocated: AtomicU64,
    sensor_samples_rejected: AtomicU64,
    audio_items_rejected: AtomicU64,
    memory_rows_rejected: AtomicU64,
}

/// Какой счётчик увеличить.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CountedEvent {
    FrameWithoutFullResult,
    FrameDroppedWhilePaused,
    FramesDiscardedOnStreamChange(u64),
    StreamChange,
    StagingCellsReallocated(u64),
    SensorSampleRejected(u64),
    AudioItemRejected,
    MemoryRowRejected,
}

/// Общее состояние для снимка. Данные о сцене в целом (скорость, длина разгона) — неизменные.
pub(crate) struct SharedStatus {
    gate: Arc<SceneGate>,
    latch: Arc<EndLatch>,
    main: StreamCells,
    secondary: Option<StreamCells>,
    limit_bytes: u64,
    used_bytes: AtomicU64,
    /// Кадры, отправленные писателю и ещё не взятые им: по ним эталоны уступают накопитель кадрам сенсора.
    frames_awaiting_writer: AtomicUsize,
    bytes_per_second: u64,
    warm_up: Duration,
    first_main_timestamp: AtomicI64,
    last_main_timestamp: AtomicI64,
    warm_up_end: Mutex<Option<SceneFrameRef>>,
    counters: CounterCells,
}

impl SharedStatus {
    pub(crate) fn new(
        gate: Arc<SceneGate>,
        latch: Arc<EndLatch>,
        has_secondary_stream: bool,
        limit_bytes: u64,
        bytes_per_second: u64,
        warm_up: Duration,
    ) -> Self {
        Self {
            gate,
            latch,
            main: StreamCells::default(),
            secondary: has_secondary_stream.then(StreamCells::default),
            limit_bytes,
            used_bytes: AtomicU64::new(0),
            frames_awaiting_writer: AtomicUsize::new(0),
            bytes_per_second,
            warm_up,
            first_main_timestamp: AtomicI64::new(NO_TIMESTAMP),
            last_main_timestamp: AtomicI64::new(NO_TIMESTAMP),
            warm_up_end: Mutex::new(None),
            counters: CounterCells::default(),
        }
    }

    /// Кадр записан: счётчики потока и объём. `scene_used_bytes` — занятый объём по писателю сцены.
    pub(crate) fn note_frame_written(
        &self,
        stream: SceneStream,
        record_bytes: u64,
        scene_used_bytes: u64,
        timestamp: SensorTimestamp,
    ) {
        let cells = match stream {
            SceneStream::Main => &self.main,
            SceneStream::Secondary => match &self.secondary {
                Some(cells) => cells,
                None => return,
            },
        };
        cells.frames.fetch_add(1, Ordering::AcqRel);
        cells.bytes.fetch_add(record_bytes, Ordering::AcqRel);
        self.used_bytes.store(scene_used_bytes, Ordering::Release);
        if stream == SceneStream::Main {
            let _ = self.first_main_timestamp.compare_exchange(
                NO_TIMESTAMP,
                timestamp.as_nanos(),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.last_main_timestamp.store(timestamp.as_nanos(), Ordering::Release);
        }
    }

    /// Кадр поставлен в очередь писателя.
    pub(crate) fn note_frame_queued(&self) {
        self.frames_awaiting_writer.fetch_add(1, Ordering::AcqRel);
    }

    /// Писатель взял кадр из очереди.
    pub(crate) fn note_frame_taken_by_writer(&self) {
        self.frames_awaiting_writer.fetch_sub(1, Ordering::AcqRel);
    }

    /// Сколько кадров ждёт писателя.
    pub(crate) fn frames_awaiting_writer(&self) -> usize {
        self.frames_awaiting_writer.load(Ordering::Acquire)
    }

    pub(crate) fn note_warm_up_end(&self, frame: SceneFrameRef) {
        *self.warm_up_end.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame);
    }

    pub(crate) fn count(&self, event: CountedEvent) {
        let cells = &self.counters;
        let (cell, amount) = match event {
            CountedEvent::FrameWithoutFullResult => (&cells.frames_without_full_result, 1),
            CountedEvent::FrameDroppedWhilePaused => (&cells.frames_dropped_while_paused, 1),
            CountedEvent::FramesDiscardedOnStreamChange(count) => (&cells.frames_discarded_on_stream_change, count),
            CountedEvent::StreamChange => (&cells.stream_changes, 1),
            CountedEvent::StagingCellsReallocated(count) => (&cells.staging_cells_reallocated, count),
            CountedEvent::SensorSampleRejected(count) => (&cells.sensor_samples_rejected, count),
            CountedEvent::AudioItemRejected => (&cells.audio_items_rejected, 1),
            CountedEvent::MemoryRowRejected => (&cells.memory_rows_rejected, 1),
        };
        cell.fetch_add(amount, Ordering::AcqRel);
    }

    fn counters(&self) -> RecorderCounters {
        let cells = &self.counters;
        let load = |cell: &AtomicU64| cell.load(Ordering::Acquire);
        RecorderCounters {
            frames_without_full_result: load(&cells.frames_without_full_result),
            frames_dropped_while_paused: load(&cells.frames_dropped_while_paused),
            frames_discarded_on_stream_change: load(&cells.frames_discarded_on_stream_change),
            stream_changes: load(&cells.stream_changes),
            staging_cells_reallocated: load(&cells.staging_cells_reallocated),
            sensor_samples_rejected: load(&cells.sensor_samples_rejected),
            audio_items_rejected: load(&cells.audio_items_rejected),
            memory_rows_rejected: load(&cells.memory_rows_rejected),
        }
    }

    /// Сколько разгона осталось по меткам сенсора записанных кадров основного потока.
    fn warm_up_remaining(&self) -> Duration {
        let first = self.first_main_timestamp.load(Ordering::Acquire);
        let last = self.last_main_timestamp.load(Ordering::Acquire);
        if first == NO_TIMESTAMP || last == NO_TIMESTAMP {
            return self.warm_up;
        }
        let elapsed = Duration::from_nanos(u64::try_from(last.saturating_sub(first)).unwrap_or(0));
        self.warm_up.saturating_sub(elapsed)
    }

    pub(crate) fn snapshot(&self) -> SceneSnapshot {
        let gate = self.gate.status();
        let warm_up_end = *self.warm_up_end.lock().unwrap_or_else(PoisonError::into_inner);
        let ending = self.latch.ending();
        let phase = if ending.is_some() {
            ScenePhase::Ended
        } else if self.gate.is_paused() {
            ScenePhase::Paused
        } else if let GateStatus::Confirmed { .. } = gate {
            if warm_up_end.is_some() {
                ScenePhase::Recording
            } else {
                ScenePhase::WarmingUp {
                    remaining: self.warm_up_remaining(),
                }
            }
        } else {
            ScenePhase::AwaitingGate
        };
        let used_bytes = self.used_bytes.load(Ordering::Acquire);
        let progress = if warm_up_end.is_some() {
            WarmUpProgress::Done
        } else {
            WarmUpProgress::InProgress
        };
        SceneSnapshot {
            phase,
            gate,
            main: self.main.totals(),
            secondary: self.secondary.as_ref().map(StreamCells::totals),
            capacity: SceneCapacity {
                limit_bytes: self.limit_bytes,
                used_bytes,
            },
            useful_remaining: useful_remaining(
                self.limit_bytes,
                used_bytes,
                self.bytes_per_second,
                self.warm_up,
                progress,
            ),
            warm_up_end,
            ending,
            counters: self.counters(),
        }
    }
}
