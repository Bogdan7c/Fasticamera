//! Словарь записей сцены (sim-04, FR69, FR85, E85, E91): номер сцены, причины конца и пропуска кадра, владельцы
//! памяти алгоритмов, а также удобные конструкторы событий сцены.
//!
//! События сцены — слой «основа»: пишутся всегда при включённом журнале (E12). Они `Copy` и не выделяют память,
//! как все остальные события основы: размер записи очереди не растёт (проверено тестом `base_queue_record_did_not_grow`).
//! Поэтому номер сцены здесь — короткая строка фиксированной ёмкости [`SceneJournalId`], а не `String`.
//!
//! Кто что пишет: рекордер и приложение — `scene_started`, `scene_warm_up_ended`, `scene_frame_not_recorded`,
//! `scene_frames_discarded`, `scene_stream_changed`, `scene_stream_ended`, `scene_ended`; владелец обработки в рендере — `memory_reset` по каждому владельцу памяти. Журнал словаря
//! версионируется (схема 2), поэтому закрытые списки причин и владельцев здесь уместны: продюсер переводит свои типы
//! в эти слова у себя.

use serde::Serialize;

use super::event::EventRecord;
use super::{CAMERA_ID_CAPACITY, InlineText};

/// Сколько байт в номере сцены. Номер — имя каталога и файла журнала, обычно это метка времени (15–25 знаков);
/// запас до 48 держит запись события в прежнем размере записи очереди.
pub const SCENE_ID_CAPACITY: usize = 48;

/// Номер сцены: имя каталога сцены и основа имени файла журнала (`<номер>.journal.jsonl`, E85).
///
/// Правило то же, что у `raw_series::scene::SceneId` и сценария переноса (`raw_series_pull.py`): латинская буква или
/// цифра первой, дальше ещё `.`, `_`, `-`. Журнал — лист графа и `raw-series` не знает, поэтому правило повторено
/// здесь; оно же гарантирует, что номер безопасен как имя файла (без разделителей путей).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SceneJournalId(InlineText<SCENE_ID_CAPACITY>);

/// Номер сцены не годится.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SceneIdError {
    /// Пустая строка.
    #[error("номер сцены пуст")]
    Empty,
    /// Длиннее [`SCENE_ID_CAPACITY`] байт (обрезки нет: номер — имя каталога, обрезанный не совпал бы с ним).
    #[error("номер сцены длиннее {SCENE_ID_CAPACITY} байт: {requested}")]
    TooLong { requested: usize },
    /// Начинается не с латинской буквы или цифры, либо есть знак кроме букв, цифр, `.`, `_`, `-`.
    #[error("номер сцены «{0}»: начинается с латинской буквы или цифры, дальше ещё «.», «_» и «-»")]
    UnsafeCharacters(String),
}

impl SceneJournalId {
    /// Проверяет и копирует номер сцены.
    pub fn new(scene_id: &str) -> Result<Self, SceneIdError> {
        if scene_id.is_empty() {
            return Err(SceneIdError::Empty);
        }
        let starts_safely = scene_id
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric());
        let is_safe = starts_safely
            && scene_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !is_safe {
            return Err(SceneIdError::UnsafeCharacters(scene_id.to_owned()));
        }
        InlineText::new(scene_id)
            .map(Self)
            .map_err(|too_long| SceneIdError::TooLong {
                requested: too_long.requested,
            })
    }

    /// Номер сцены текстом.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Поток камеры в событиях сцены: основная камера или вторая (режим двух камер). Номера кадров у камер свои, поэтому
/// событие о кадре без потока было бы неоднозначным. Слова те же, что у `SceneStream` формата сцены (`main`, `secondary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneJournalStream {
    /// Основная камера: то, что показывает видоискатель.
    Main,
    /// Вторая камера режима двух камер.
    Secondary,
}

/// Какая причина помешала рекордеру записать кадр (`reason` у `scene_frame_not_recorded` и `scene_frames_discarded`).
/// Первые две причины — конец сцены (FR69); `stream_changed` — нет: смена объектива нормальна, но выброшенные при ней
/// кадры названы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneFrameNotRecordedReason {
    /// Очередь рекордера полна: накопитель не успевал. Слово совпадает с `SkipReason::QueueOverflow` формата сцены.
    QueueOverflow,
    /// Буфер кадра не читается (камера уже отозвала его или чтение отказало). Слово совпадает с `SkipReason::BufferReadFailed`.
    BufferReadFailed,
    /// Поток камеры сменился, а кадры, лежавшие в очереди рекордера, выброшены. Сцена продолжается. То же слово несёт
    /// сегмент сцены, открытый сменой (`opening.kind = stream_changed`, `opening.frames_not_recorded_before`).
    StreamChanged,
}

/// Почему посреди сцены сменился поток (`scene_stream_changed.cause`). Слова те же, что у причины сегмента сцены
/// (`opening.cause`): инструмент на ПК сверяет их один к одному.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneStreamChangeCause {
    /// Камера другая: переворот или смена объектива.
    CameraSwitched,
    /// Камера та же, поток собран заново (смена частоты, восстановление после сбоя).
    StreamRestarted,
}

/// Кадр на стыке потоков: номер и метка сенсора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneFrameMark {
    pub seq: u64,
    pub sensor_ns: i64,
}

/// Смена потока посреди сцены: что было последним у прежнего и первым у нового.
///
/// Номера кадров у потока сквозные, поэтому номера между `last_seq` и `seq`, не названные событием
/// `scene_frames_discarded`, — это кадры, не дождавшиеся ответа камеры: их не обработал и телефон. Метка нового потока
/// может быть чуть раньше прежней: при обмене с тёплой камерой обе какое-то время снимали одновременно.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SceneStreamChange {
    stream: SceneJournalStream,
    cause: SceneStreamChangeCause,
    /// Камера нового потока; `None` — её идентификатор не поместился в запись (такого у Camera2 не бывает).
    #[serde(skip_serializing_if = "Option::is_none")]
    camera: Option<InlineText<CAMERA_ID_CAPACITY>>,
    last_seq: u64,
    last_sensor_ns: i64,
    seq: u64,
    sensor_ns: i64,
    /// Сколько кадров очереди рекордера выброшено сменой (номера — в `scene_frames_discarded`).
    discarded: u32,
}

impl SceneStreamChange {
    /// `last` — последний записанный кадр прежнего потока, `first` — первый записанный кадр нового.
    pub fn new(
        stream: SceneJournalStream,
        cause: SceneStreamChangeCause,
        camera_id: &str,
        last: SceneFrameMark,
        first: SceneFrameMark,
        discarded: u32,
    ) -> Self {
        Self {
            stream,
            cause,
            camera: InlineText::new(camera_id).ok(),
            last_seq: last.seq,
            last_sensor_ns: last.sensor_ns,
            seq: first.seq,
            sensor_ns: first.sensor_ns,
            discarded,
        }
    }
}

/// Почему сцена кончилась (`scene_ended.reason`). Слова повторяют конец сцены в манифесте (`outcome.ending.kind`)
/// плюс `app_paused` (приложение ушло в фон: сцена кончена, а не потеряна).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneEndReason {
    /// Остановил человек или сценарий.
    Stopped,
    /// Достигнут предел объёма сцены (штатный конец, FR68).
    SizeLimit,
    /// На накопителе кончилось место.
    OutOfSpace,
    /// Рекордер потерял кадр (очередь полна или буфер не читается, FR69).
    RecorderLost,
    /// Накопитель отказал при записи.
    WriteFailed,
    /// Камера перестала отдавать кадры (отключение, перезапуск потока).
    CameraInterrupted,
    /// Приложение ушло в фон.
    AppPaused,
}

/// Чья память алгоритмов сброшена на старте сцены (`memory_reset.owner`, E91, E99). Закрытый список журнала:
/// новый владелец памяти — новое слово и новая версия схемы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOwner {
    /// История шумодава (кадры, накопленные в памяти).
    DenoiseHistory,
    /// Опора совмещения шумодава.
    AlignmentReference,
    /// Долгая память стабилизатора (сдвиг после упора, автозум, горизонт, оптическая часть).
    StabilizerLongMemory,
    /// Автоэкспозиция рендера (FR87).
    AutoExposure,
    /// Расписание замеров (опоры шумодава и замера экспозиции).
    MeteringSchedule,
    /// Селектор плана зума.
    ZoomPlanSelector,
    /// Удержание белого второй камеры (`Dual-Cam`): полоса нечувствительности вокруг прежнего значения без срока
    /// давности. Единственная память пути второй камеры; шумодава, совмещения, AE и стабилизатора у неё нет.
    SecondaryWhiteStabilizer,
}

/// Почему память сброшена (`memory_reset.cause`). Пока одна причина; поле нужно, чтобы запись читалась так же,
/// как `denoise_reset.cause`, и новая причина не меняла вид записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneMemoryResetCause {
    /// Граница начала сцены (E98, E99).
    SceneStart,
}

impl EventRecord {
    /// Сцена началась: первый записываемый кадр `first_sequence`, разгон длится `warm_up_ns` (FR85).
    pub fn scene_started(scene_id: SceneJournalId, first_sequence: u64, warm_up_ns: u64) -> Self {
        Self::SceneStarted {
            scene_id,
            first_sequence,
            warm_up_ns,
        }
    }

    /// Разгон кончился на кадре `seq`: с него сцена «готова» (FR85).
    pub fn scene_warm_up_ended(seq: u64, sensor_ns: i64) -> Self {
        Self::SceneWarmUpEnded { seq, sensor_ns }
    }

    /// Рекордер не записал кадр `seq` потока `stream` (это конец сцены, FR69); потеря кадра камерой — отдельное событие
    /// `frame_lost`.
    pub fn scene_frame_not_recorded(
        stream: SceneJournalStream,
        seq: u64,
        sensor_ns: i64,
        reason: SceneFrameNotRecordedReason,
    ) -> Self {
        Self::SceneFrameNotRecorded {
            stream,
            seq,
            sensor_ns,
            reason,
        }
    }

    /// Рекордер выбросил `count` кадров потока `stream` с номерами от `first_seq` до `last_seq` (сцена не кончается).
    /// Одно событие на отрезок: меток времени у выброшенных кадров рекордер не видит.
    pub fn scene_frames_discarded(
        stream: SceneJournalStream,
        first_seq: u64,
        last_seq: u64,
        count: u64,
        reason: SceneFrameNotRecordedReason,
    ) -> Self {
        Self::SceneFramesDiscarded {
            stream,
            first_seq,
            last_seq,
            count,
            reason,
        }
    }

    /// Посреди сцены сменился поток камеры; сцена продолжается.
    pub fn scene_stream_changed(change: SceneStreamChange) -> Self {
        Self::SceneStreamChanged(change)
    }

    /// Поток `stream` кончился и за срок не вернулся, сцена идёт без него; `last` — его последний записанный кадр.
    pub fn scene_stream_ended(stream: SceneJournalStream, last: Option<SceneFrameMark>) -> Self {
        Self::SceneStreamEnded {
            stream,
            last_seq: last.map(|mark| mark.seq),
            last_sensor_ns: last.map(|mark| mark.sensor_ns),
        }
    }

    /// Сцена кончилась по причине `reason`; `last_seq` — последний записанный кадр (`None` — не записано ни одного).
    pub fn scene_ended(reason: SceneEndReason, last_seq: Option<u64>) -> Self {
        Self::SceneEnded { reason, last_seq }
    }

    /// Память алгоритма `owner` сброшена перед кадром `seq` потока `stream` на старте сцены.
    pub fn memory_reset(
        stream: SceneJournalStream,
        seq: u64,
        sensor_ns: i64,
        owner: MemoryOwner,
        cause: SceneMemoryResetCause,
    ) -> Self {
        Self::MemoryReset {
            stream,
            seq,
            sensor_ns,
            owner,
            cause,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::record::BaseRecord;

    fn as_json(event: EventRecord) -> serde_json::Value {
        serde_json::to_value(BaseRecord::Event(event)).unwrap()
    }

    #[test]
    fn scene_id_accepts_the_directory_name_rule_and_nothing_else() {
        assert_eq!(
            SceneJournalId::new("scene-20261218_153012.a").unwrap().as_str(),
            "scene-20261218_153012.a"
        );
        assert_eq!(SceneJournalId::new(""), Err(SceneIdError::Empty));
        for unsafe_id in [".hidden", "-rf", "a/b", "a b", "сцена", "a;b", "../x"] {
            assert!(
                matches!(SceneJournalId::new(unsafe_id), Err(SceneIdError::UnsafeCharacters(_))),
                "{unsafe_id}"
            );
        }
        let too_long = "a".repeat(SCENE_ID_CAPACITY + 1);
        assert_eq!(
            SceneJournalId::new(&too_long),
            Err(SceneIdError::TooLong {
                requested: SCENE_ID_CAPACITY + 1
            })
        );
        assert!(
            SceneJournalId::new(&"a".repeat(SCENE_ID_CAPACITY)).is_ok(),
            "ровно по ёмкости — можно"
        );
    }

    #[test]
    fn scene_started_is_written_with_the_scene_id_first_frame_and_warm_up() {
        let scene_id = SceneJournalId::new("scene-1").unwrap();

        let line = as_json(EventRecord::scene_started(scene_id, 120, 3_000_000_000));

        assert_eq!(
            line,
            json!({"k": "event", "event": "scene_started", "scene_id": "scene-1",
                   "first_sequence": 120, "warm_up_ns": 3_000_000_000_u64})
        );
    }

    #[test]
    fn warm_up_end_and_unrecorded_frame_name_the_frame_the_stream_and_the_reason() {
        assert_eq!(
            as_json(EventRecord::scene_warm_up_ended(300, 9_000)),
            json!({"k": "event", "event": "scene_warm_up_ended", "seq": 300, "sensor_ns": 9_000})
        );
        assert_eq!(
            as_json(EventRecord::scene_frame_not_recorded(
                SceneJournalStream::Main,
                412,
                7_000,
                SceneFrameNotRecordedReason::QueueOverflow
            )),
            json!({"k": "event", "event": "scene_frame_not_recorded", "stream": "main", "seq": 412,
                   "sensor_ns": 7_000, "reason": "queue_overflow"})
        );
        let secondary = as_json(EventRecord::scene_frame_not_recorded(
            SceneJournalStream::Secondary,
            413,
            7_100,
            SceneFrameNotRecordedReason::BufferReadFailed,
        ));
        assert_eq!(secondary["stream"], "secondary");
        assert_eq!(secondary["reason"], "buffer_read_failed");
    }

    #[test]
    fn discarded_frames_are_one_event_with_the_range_the_count_and_the_stream_change_reason() {
        assert_eq!(
            as_json(EventRecord::scene_frames_discarded(
                SceneJournalStream::Main,
                40,
                42,
                3,
                SceneFrameNotRecordedReason::StreamChanged
            )),
            json!({"k": "event", "event": "scene_frames_discarded", "stream": "main", "first_seq": 40,
                   "last_seq": 42, "count": 3, "reason": "stream_changed"})
        );
    }

    #[test]
    fn a_stream_change_names_the_new_camera_and_both_sides_of_the_seam() {
        let change = SceneStreamChange::new(
            SceneJournalStream::Main,
            SceneStreamChangeCause::CameraSwitched,
            "1",
            SceneFrameMark {
                seq: 288,
                sensor_ns: 5_000,
            },
            SceneFrameMark {
                seq: 291,
                sensor_ns: 9_000,
            },
            1,
        );
        assert_eq!(
            as_json(EventRecord::scene_stream_changed(change)),
            json!({"k": "event", "event": "scene_stream_changed", "stream": "main", "cause": "camera_switched",
                   "camera": "1", "last_seq": 288, "last_sensor_ns": 5_000, "seq": 291, "sensor_ns": 9_000,
                   "discarded": 1})
        );
        let restarted = SceneStreamChange {
            cause: SceneStreamChangeCause::StreamRestarted,
            ..change
        };
        assert_eq!(
            as_json(EventRecord::scene_stream_changed(restarted))["cause"],
            "stream_restarted"
        );
    }

    #[test]
    fn a_stream_that_never_came_back_names_its_last_frame_if_it_had_one() {
        assert_eq!(
            as_json(EventRecord::scene_stream_ended(
                SceneJournalStream::Secondary,
                Some(SceneFrameMark {
                    seq: 120,
                    sensor_ns: 7_000
                })
            )),
            json!({"k": "event", "event": "scene_stream_ended", "stream": "secondary", "last_seq": 120,
                   "last_sensor_ns": 7_000})
        );
        assert_eq!(
            as_json(EventRecord::scene_stream_ended(SceneJournalStream::Secondary, None)),
            json!({"k": "event", "event": "scene_stream_ended", "stream": "secondary"})
        );
    }

    #[test]
    fn scene_ended_omits_the_last_frame_when_nothing_was_recorded() {
        assert_eq!(
            as_json(EventRecord::scene_ended(SceneEndReason::RecorderLost, Some(411))),
            json!({"k": "event", "event": "scene_ended", "reason": "recorder_lost", "last_seq": 411})
        );
        assert_eq!(
            as_json(EventRecord::scene_ended(SceneEndReason::AppPaused, None)),
            json!({"k": "event", "event": "scene_ended", "reason": "app_paused"})
        );
    }

    #[test]
    fn every_end_reason_and_memory_owner_has_its_own_word() {
        let end_words: Vec<String> = [
            SceneEndReason::Stopped,
            SceneEndReason::SizeLimit,
            SceneEndReason::OutOfSpace,
            SceneEndReason::RecorderLost,
            SceneEndReason::WriteFailed,
            SceneEndReason::CameraInterrupted,
            SceneEndReason::AppPaused,
        ]
        .map(|reason| {
            as_json(EventRecord::scene_ended(reason, None))["reason"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .to_vec();
        assert_eq!(
            end_words,
            [
                "stopped",
                "size_limit",
                "out_of_space",
                "recorder_lost",
                "write_failed",
                "camera_interrupted",
                "app_paused"
            ]
        );

        let owner_words: Vec<String> = [
            MemoryOwner::DenoiseHistory,
            MemoryOwner::AlignmentReference,
            MemoryOwner::StabilizerLongMemory,
            MemoryOwner::AutoExposure,
            MemoryOwner::MeteringSchedule,
            MemoryOwner::ZoomPlanSelector,
            MemoryOwner::SecondaryWhiteStabilizer,
        ]
        .map(|owner| {
            as_json(EventRecord::memory_reset(
                SceneJournalStream::Main,
                1,
                2,
                owner,
                SceneMemoryResetCause::SceneStart,
            ))["owner"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .to_vec();
        assert_eq!(
            owner_words,
            [
                "denoise_history",
                "alignment_reference",
                "stabilizer_long_memory",
                "auto_exposure",
                "metering_schedule",
                "zoom_plan_selector",
                "secondary_white_stabilizer"
            ]
        );
    }

    #[test]
    fn memory_reset_names_stream_owner_and_cause() {
        assert_eq!(
            as_json(EventRecord::memory_reset(
                SceneJournalStream::Main,
                120,
                5_000,
                MemoryOwner::DenoiseHistory,
                SceneMemoryResetCause::SceneStart
            )),
            json!({"k": "event", "event": "memory_reset", "stream": "main", "seq": 120, "sensor_ns": 5_000,
                   "owner": "denoise_history", "cause": "scene_start"})
        );
        // Номера кадров у потоков свои: запись второй камеры без названного потока была бы неоднозначной.
        assert_eq!(
            as_json(EventRecord::memory_reset(
                SceneJournalStream::Secondary,
                7,
                6_000,
                MemoryOwner::SecondaryWhiteStabilizer,
                SceneMemoryResetCause::SceneStart
            )),
            json!({"k": "event", "event": "memory_reset", "stream": "secondary", "seq": 7, "sensor_ns": 6_000,
                   "owner": "secondary_white_stabilizer", "cause": "scene_start"})
        );
    }

    #[test]
    fn scene_events_are_named_for_the_footer_counts() {
        let scene_id = SceneJournalId::new("s").unwrap();
        let names = [
            EventRecord::scene_started(scene_id, 1, 2).name(),
            EventRecord::scene_warm_up_ended(1, 2).name(),
            EventRecord::scene_frame_not_recorded(
                SceneJournalStream::Main,
                1,
                2,
                SceneFrameNotRecordedReason::QueueOverflow,
            )
            .name(),
            EventRecord::scene_frames_discarded(
                SceneJournalStream::Main,
                1,
                2,
                2,
                SceneFrameNotRecordedReason::StreamChanged,
            )
            .name(),
            EventRecord::scene_stream_changed(SceneStreamChange::new(
                SceneJournalStream::Main,
                SceneStreamChangeCause::CameraSwitched,
                "1",
                SceneFrameMark { seq: 1, sensor_ns: 1 },
                SceneFrameMark { seq: 2, sensor_ns: 2 },
                0,
            ))
            .name(),
            EventRecord::scene_stream_ended(SceneJournalStream::Secondary, None).name(),
            EventRecord::scene_ended(SceneEndReason::Stopped, None).name(),
            EventRecord::memory_reset(
                SceneJournalStream::Main,
                1,
                2,
                MemoryOwner::AutoExposure,
                SceneMemoryResetCause::SceneStart,
            )
            .name(),
        ];
        assert_eq!(
            names,
            [
                "scene_started",
                "scene_warm_up_ended",
                "scene_frame_not_recorded",
                "scene_frames_discarded",
                "scene_stream_changed",
                "scene_stream_ended",
                "scene_ended",
                "memory_reset"
            ]
        );
    }
}
