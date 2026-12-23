//! Журнал («чёрный ящик») со стороны потока кадров: запись `camera_frame` на каждый опубликованный кадр и
//! событие `frame_lost{camera_lost}` на каждую потерю кадров камерой.
//!
//! # Что отдаёт поток
//! * `camera_frame` — в момент публикации кадра (пара кадр + метаданные замкнулась или метаданные не пришли за
//!   `pairing_timeout_ms`). Публикует тот поток камеры, чей вызов замкнул пару, поэтому запись несёт данные
//!   именно этой публикации: номер `seq`, время сенсора и покадровые метаданные (или причину их отсутствия).
//! * `frame_lost{reason: camera_lost}` — если перед публикуемым кадром дыра в метках сенсора
//!   ([`CameraLossBeforeFrame::Lost`], решает `camera_loss_watch` при приёме кадра). Потерянные кадры своих
//!   `seq` и `sensor_ns` не имеют, поэтому событие их не несёт: только `lost_frames` (сколько) и
//!   `frame_number` (номер кадра Camera2, на котором потеря замечена, — номер первого кадра ПОСЛЕ дыры).
//!   Номер известен лишь после спаривания с результатом, потому событие отдаётся при публикации кадра, а не при
//!   приёме; у кадра без метаданных ключ `frame_number` не пишется (не выдумываем).
//!
//! * `frame_discarded{place: viewfinder_queue}` — кадр, который очередь видоискателя выбросила, не отдав рендеру
//!   (сброс очереди при конце потока, смене камеры и обмене с тёплой, опоздавшая публикация видеопути). Кадр уже
//!   записан как `camera_frame`, поэтому событие стоит после его записи. Что именно называется, а что нет, — в
//!   [`super::discard`].
//! * `frame_skipped` — намеренный пропуск фото-видоискателя (sim-11): кадр замещён более новым (`LatestWins`,
//!   опоздавшая публикация) или выброшен переполненным буфером с запасом. Это обычная работа, а не потеря, но без
//!   названия порт не узнал бы, какие кадры телефон не показывал.
//! * Записи слоёв `exposure_frame`, `white_hint`, `focus_frame` (сессия 05, [`layers`]) — рядом с `camera_frame`,
//!   только для кадров с результатом и только для включённых слоёв.
//! * Событие основы `exposure_stamp_lost{seq, sensor_ns, origin}` — если у опубликованного кадра с результатом метка
//!   экспозиции запроса не вернулась ([`FrameExposureStamp::Lost`]). Событие основы, а не слоя: сбой системы виден
//!   при любом наборе слоёв (E12). Это тот же факт, что считает счётчик потерянных меток camera-android (E21).
//!
//! # Инварианты
//! 1. Запись журнала НЕ отдаётся под замком хаба. Под замком собираются готовые значения записей в
//!    [`DeferredJournal`] (часть [`super::deferred::Deferred`]); `StreamHub::with_state` отдаёт их приёмнику уже
//!    после отпускания замка, на том же потоке камеры, раньше возвратов буферов камере (так метка времени
//!    записи ближе к моменту публикации).
//! 2. Без аллокаций на кадр: первые [`INLINE_RECORDS`] записей основы и первые [`INLINE_LAYER_FRAMES`] наборов
//!    записей слоёв одного вызова хранятся в массивах на стеке (обычный кадр даёт одну-две записи основы и один набор
//!    слоёв). Куча нужна, только если один вызов публикует
//!    пачку кадров (истёк пакет ожидающих) — тогда запись не теряется, а уходит в `overflow`.
//! 3. Журнал только наблюдает: счётчики и решения потока от него не зависят. Выключенный журнал (или его
//!    отсутствие) — записи даже не собираются; выключенный слой не собирает свою запись, даже когда включена основа.

mod inline_queue;
mod layers;

use std::sync::OnceLock;

use camera_contract::exposure_stamp::FrameExposureStamp;
use camera_contract::frame_passport::{FrameCaptureDetails, FrameCaptureMeta, MissingCaptureMeta, RawFramePassport};
use frame_journal::record::{
    BaseRecord, CameraFrameRecord, EventRecord, FrameDiscardCause, FrameDiscardPlace, FrameLostReason, FrameSkipReason,
    MetaState, StaticLabel,
};
use frame_journal::{JournalSink, LayerSet};

use self::inline_queue::InlineQueue;
use self::layers::{FrameKey, FrameLayerRecords, enabled_layers, result_origin};
use crate::counters::CameraLossBeforeFrame;

/// Сколько записей основы одного вызова хаба держим без кучи: потеря + кадр + потерянная метка на одну публикацию
/// и ещё одна публикация (например, кадр, дождавшийся таймаута пары, и текущий кадр в одном вызове). Событие
/// `frame_discarded` или `frame_skipped` опоздавшего и замещённого кадра добавляется к его публикации; сброс очереди при смене потока может назвать
/// кадров больше — тогда лишнее уходит в кучу, но только при включённом журнале и на смене потока, не на кадре.
const INLINE_RECORDS: usize = 6;

/// Сколько наборов записей слоёв держим без кучи: по одному на каждую из двух публикаций вызова.
const INLINE_LAYER_FRAMES: usize = 2;

/// Что стало с попыткой подключить журнал к потоку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalAttachment {
    /// Приёмник подключён: с этого момента поток отдаёт ему записи.
    Attached,
    /// Приёмник уже был подключён раньше: остался прежний, новый проигнорирован. Подключение разовое, чтобы
    /// чтение приёмника на потоке камеры оставалось атомарной загрузкой без замка.
    AlreadyAttached,
}

/// Место приёмника журнала в хабе: пусто (журнала нет) или один подключённый приёмник на всю жизнь потока.
///
/// `OnceLock`: чтение на горячем пути — атомарная загрузка без замка и без ожидания.
#[derive(Default)]
pub(super) struct JournalPort {
    sink: OnceLock<JournalSink>,
}

impl JournalPort {
    pub(super) fn attach(&self, sink: JournalSink) -> JournalAttachment {
        match self.sink.set(sink) {
            Ok(()) => JournalAttachment::Attached,
            Err(_ignored_sink) => JournalAttachment::AlreadyAttached,
        }
    }

    /// Подключённый приёмник, если он есть.
    pub(super) fn sink(&self) -> Option<&JournalSink> {
        self.sink.get()
    }

    /// Надо ли собирать записи в этом вызове хаба: журнал подключён и включён.
    pub(super) fn collection(&self) -> JournalCollection {
        match self.sink.get() {
            Some(sink) if sink.is_base_active() => JournalCollection::Enabled {
                layers: enabled_layers(sink),
            },
            Some(_) | None => JournalCollection::Disabled,
        }
    }
}

/// Собирает ли вызов хаба записи журнала (решается один раз при входе в `with_state`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum JournalCollection {
    /// Журнал подключён и включён: основа пишется всегда, слои — только перечисленные.
    Enabled { layers: LayerSet },
    /// Журнала нет или он выключен: записи не собираем.
    #[default]
    Disabled,
}

/// Записи журнала, решённые под замком хаба и отдаваемые после него (см. инварианты модуля).
pub(super) struct DeferredJournal {
    collection: JournalCollection,
    /// Записи основы (кадр, потеря камеры, потерянная метка): без кучи на обычном кадре.
    base: InlineQueue<BaseRecord, INLINE_RECORDS>,
    /// Записи слоёв опубликованных кадров: без кучи на обычном кадре.
    layers: InlineQueue<FrameLayerRecords, INLINE_LAYER_FRAMES>,
}

impl Default for DeferredJournal {
    fn default() -> Self {
        Self::collecting(JournalCollection::Disabled)
    }
}

impl DeferredJournal {
    pub(super) fn collecting(collection: JournalCollection) -> Self {
        Self {
            collection,
            base: InlineQueue::default(),
            layers: InlineQueue::default(),
        }
    }

    /// Кадр опубликован: потеря камеры перед ним (если была), затем сам кадр, затем (у кадра с результатом) его
    /// записи слоёв и событие потерянной метки. Зовётся под замком хаба и только запоминает готовые значения.
    pub(super) fn note_frame_published(
        &mut self,
        passport: &RawFramePassport,
        camera_loss_before: CameraLossBeforeFrame,
    ) {
        let JournalCollection::Enabled { layers } = self.collection else {
            return;
        };
        if let CameraLossBeforeFrame::Lost { frames } = camera_loss_before {
            self.base
                .push(camera_lost_record(frames, camera_frame_number(&passport.capture)));
        }
        self.base.push(BaseRecord::CameraFrame(camera_frame_record(passport)));
        // Кадр без результата: слоям нечего сказать, причину пустоты уже несёт `camera_frame.missing_reason`.
        let FrameCaptureMeta::Paired(details) = &passport.capture else {
            return;
        };
        let key = FrameKey {
            seq: passport.sequence.0,
            sensor_ns: passport.sensor_timestamp.as_nanos(),
        };
        if let Some(record) = exposure_stamp_lost_record(key, details) {
            self.base.push(record);
        }
        if let Some(records) = FrameLayerRecords::collect(layers, key, details) {
            self.layers.push(records);
        }
    }

    /// Кадр выброшен очередью видоискателя, не дойдя до рендера: название под замком хаба (как и `camera_frame`),
    /// запись уйдёт приёмнику после замка. Журнал выключен — ничего не собирается и память не выделяется.
    pub(super) fn note_viewfinder_frame_discarded(&mut self, passport: &RawFramePassport, cause: FrameDiscardCause) {
        if !matches!(self.collection, JournalCollection::Enabled { .. }) {
            return;
        }
        self.base.push(BaseRecord::Event(EventRecord::frame_discarded(
            passport.sequence.0,
            passport.sensor_timestamp.as_nanos(),
            FrameDiscardPlace::ViewfinderQueue,
            cause,
        )));
    }

    /// Кадр намеренно не попадёт на экран (замещён более новым, не поместился в буфер): название под замком хаба,
    /// запись — после него. Журнал выключен — ничего не собирается.
    pub(super) fn note_viewfinder_frame_skipped(&mut self, passport: &RawFramePassport, reason: FrameSkipReason) {
        if !matches!(self.collection, JournalCollection::Enabled { .. }) {
            return;
        }
        self.base.push(BaseRecord::Event(EventRecord::FrameSkipped {
            seq: passport.sequence.0,
            sensor_ns: passport.sensor_timestamp.as_nanos(),
            reason,
        }));
    }

    /// Сколько записей основы ждёт отдачи (для теста: выключенный журнал не копит ничего).
    #[cfg(test)]
    pub(super) fn pending_base_records(&self) -> usize {
        self.base.len()
    }

    /// Отдаёт накопленное приёмнику (основа, затем слои) в порядке появления и опустошает копилку. Зовётся строго
    /// БЕЗ замка хаба.
    pub(super) fn emit_to(&mut self, sink: &JournalSink) {
        self.base.drain(|record| emit_record(sink, record));
        self.layers.drain(|records| records.emit_to(sink));
    }
}

/// Одна отдача приёмнику: без ожидания; выключенный журнал не вызывает замыкание.
fn emit_record(sink: &JournalSink, record: BaseRecord) {
    sink.emit_base(|| {
        #[cfg(test)]
        tests_probe::run();
        record
    });
}

/// Запись `camera_frame` по паспорту опубликованного кадра. Поля метаданных — как отдал HAL, ничего не
/// исправляем: `reported_frame_duration` в режиме CamX 4:3@60 ложный, и это факт камеры, а не ошибка записи.
fn camera_frame_record(passport: &RawFramePassport) -> CameraFrameRecord {
    let seq = passport.sequence.0;
    let sensor_ns = passport.sensor_timestamp.as_nanos();
    match &passport.capture {
        FrameCaptureMeta::Paired(details) => CameraFrameRecord {
            seq,
            sensor_ns,
            frame_number: Some(details.result.frame_number.0),
            exposure_ns: details
                .result
                .exposure_time
                .map(|exposure| u64::try_from(exposure.as_nanos()).unwrap_or(u64::MAX)),
            iso: details.result.sensitivity_iso,
            frame_duration_ns: details
                .result
                .reported_frame_duration
                .map(|duration| duration.as_nanos()),
            meta: MetaState::Paired,
            missing_reason: None,
        },
        FrameCaptureMeta::Missing { reason } => CameraFrameRecord {
            seq,
            sensor_ns,
            frame_number: None,
            exposure_ns: None,
            iso: None,
            frame_duration_ns: None,
            meta: MetaState::Missing,
            missing_reason: Some(missing_reason_label(*reason)),
        },
    }
}

/// Событие основы «метка экспозиции запроса не вернулась» для кадра с результатом; `None`, если метка на месте.
/// `origin` отличает «нет контекста запроса» (`unknown`) от «запись вытеснена из таблицы» (`repeating`).
fn exposure_stamp_lost_record(key: FrameKey, details: &FrameCaptureDetails) -> Option<BaseRecord> {
    match details.result.three_a.exposure_stamp {
        FrameExposureStamp::Echoed { .. } => None,
        FrameExposureStamp::Lost => Some(BaseRecord::Event(EventRecord::ExposureStampLost {
            seq: key.seq,
            sensor_ns: key.sensor_ns,
            origin: result_origin(details.result.three_a.origin),
        })),
    }
}

/// Номер кадра Camera2, если метаданные кадра пришли.
fn camera_frame_number(capture: &FrameCaptureMeta) -> Option<i64> {
    capture.details().map(|details| details.result.frame_number.0)
}

/// Событие «камера потеряла кадры»: ключи `seq`/`sensor_ns` не пишутся (у потерянных кадров их нет).
fn camera_lost_record(lost_frames: u64, frame_number: Option<i64>) -> BaseRecord {
    BaseRecord::Event(EventRecord::FrameLost {
        reason: FrameLostReason::CameraLost,
        seq: None,
        sensor_ns: None,
        pts_ns: None,
        // Число потерянных кадров не помещается в u32 только при сбое счёта: насыщаем, а не обрезаем.
        lost_frames: Some(u32::try_from(lost_frames).unwrap_or(u32::MAX)),
        frame_number,
        place: None,
    })
}

/// Метка причины отсутствия метаданных для `camera_frame.missing_reason` (snake_case).
///
/// Перечисление живёт в `camera-contract`, поэтому перевод — функция этого модуля, а не метод перечисления.
/// Значения: `pairing_timed_out` (результат с такой меткой не пришёл за время ожидания пары) и
/// `stream_stopped` (поток остановили, пока кадр ждал пару).
pub(super) fn missing_reason_label(reason: MissingCaptureMeta) -> StaticLabel {
    match reason {
        MissingCaptureMeta::PairingTimedOut => StaticLabel::new("pairing_timed_out"),
        MissingCaptureMeta::StreamStopped => StaticLabel::new("stream_stopped"),
    }
}

/// Тестовый крючок: вызывается ВНУТРИ замыкания `make` приёмника, то есть в момент, когда запись реально
/// собирается для отдачи. Тест подставляет проверку «замок хаба сейчас свободен».
#[cfg(test)]
pub(super) mod tests_probe {
    use std::cell::RefCell;

    thread_local! {
        static PROBE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    /// Ставит крючок для текущего потока (потоки тестов независимы).
    pub(in crate::stream) fn install(probe: impl Fn() + 'static) {
        PROBE.with(|slot| *slot.borrow_mut() = Some(Box::new(probe)));
    }

    pub(super) fn run() {
        PROBE.with(|slot| {
            if let Some(probe) = slot.borrow().as_ref() {
                probe();
            }
        });
    }
}
