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
//! # Инварианты
//! 1. Запись журнала НЕ отдаётся под замком хаба. Под замком собираются готовые значения записей в
//!    [`DeferredJournal`] (часть [`super::deferred::Deferred`]); `StreamHub::with_state` отдаёт их приёмнику уже
//!    после отпускания замка, на том же потоке камеры, раньше возвратов буферов камере (так метка времени
//!    записи ближе к моменту публикации).
//! 2. Без аллокаций на кадр: первые [`INLINE_RECORDS`] записей одного вызова хранятся в массиве на стеке
//!    (обычный кадр даёт одну-две записи: потеря + кадр). Куча нужна, только если один вызов публикует
//!    пачку кадров (истёк пакет ожидающих) — тогда запись не теряется, а уходит в `overflow`.
//! 3. Журнал только наблюдает: счётчики и решения потока от него не зависят. Выключенный журнал (или его
//!    отсутствие) — записи даже не собираются.

use std::sync::OnceLock;

use camera_contract::frame_passport::{FrameCaptureMeta, MissingCaptureMeta, RawFramePassport};
use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, CameraFrameRecord, EventRecord, FrameLostReason, MetaState, StaticLabel};

use crate::counters::CameraLossBeforeFrame;

/// Сколько записей одного вызова хаба держим без кучи: потеря + кадр на одну публикацию, и ещё одна публикация
/// (например, кадр, дождавшийся таймаута пары, и текущий кадр в одном вызове).
const INLINE_RECORDS: usize = 4;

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
            Some(sink) if sink.is_base_active() => JournalCollection::Enabled,
            Some(_) | None => JournalCollection::Disabled,
        }
    }
}

/// Собирает ли вызов хаба записи журнала (решается один раз при входе в `with_state`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum JournalCollection {
    /// Журнал подключён и включён.
    Enabled,
    /// Журнала нет или он выключен: записи не собираем.
    #[default]
    Disabled,
}

/// Записи журнала, решённые под замком хаба и отдаваемые после него (см. инварианты модуля).
pub(super) struct DeferredJournal {
    collection: JournalCollection,
    /// Первые записи вызова (без кучи); занято `inline_len` ячеек.
    inline: [Option<BaseRecord>; INLINE_RECORDS],
    inline_len: usize,
    /// Записи сверх `INLINE_RECORDS`: редкий путь пачки публикаций, память нужна только тут.
    overflow: Vec<BaseRecord>,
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
            inline: [None; INLINE_RECORDS],
            inline_len: 0,
            overflow: Vec::new(),
        }
    }

    /// Кадр опубликован: потеря камеры перед ним (если была), затем сам кадр. Зовётся под замком хаба и
    /// только запоминает готовые значения.
    pub(super) fn note_frame_published(
        &mut self,
        passport: &RawFramePassport,
        camera_loss_before: CameraLossBeforeFrame,
    ) {
        if self.collection == JournalCollection::Disabled {
            return;
        }
        if let CameraLossBeforeFrame::Lost { frames } = camera_loss_before {
            self.push(camera_lost_record(frames, camera_frame_number(&passport.capture)));
        }
        self.push(BaseRecord::CameraFrame(camera_frame_record(passport)));
    }

    fn push(&mut self, record: BaseRecord) {
        match self.inline.get_mut(self.inline_len) {
            Some(slot) => {
                *slot = Some(record);
                self.inline_len += 1;
            }
            None => self.overflow.push(record),
        }
    }

    /// Отдаёт накопленное приёмнику в порядке появления и опустошает копилку. Зовётся строго БЕЗ замка хаба.
    pub(super) fn emit_to(&mut self, sink: &JournalSink) {
        for slot in self.inline.iter_mut().take(self.inline_len) {
            if let Some(record) = slot.take() {
                emit_record(sink, record);
            }
        }
        self.inline_len = 0;
        for record in self.overflow.drain(..) {
            emit_record(sink, record);
        }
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
