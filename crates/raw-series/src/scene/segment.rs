//! Сегмент сцены: отрезок кадров одного потока в одном файле, со своим паспортом.
//!
//! # Сегмент и непрерывный поток
//! Новый сегмент начинается в двух разных случаях, и путать их нельзя:
//! * поток камеры сменился (другой объектив, режим, частота, перезапуск) — у кадров новый паспорт;
//! * файл кадров дорос до предела размера или запись сняли с паузы — камера ничего об этом не знает, поток
//!   тот же.
//!
//! Поэтому у сегмента есть причина начала ([`SegmentOpening`]) и номер непрерывного потока
//! ([`SegmentHeader::run`]): он растёт только при смене потока. Читатель отдаёт на весь непрерывный поток
//! один и тот же паспорт (`Arc`): продукт узнаёт смену потока по указателю на паспорт, и разрез файла по
//! размеру не должен выглядеть для него как смена объектива.
//!
//! Заголовок пишется отдельным файлом ДО первого кадра: оборванную сцену без итогового манифеста можно
//! прочитать по одним заголовкам и индексам.

use std::fmt;
use std::num::NonZeroU64;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use serde::{Deserialize, Serialize};
use shell_contract::clock::BoottimeNanos;

use super::manifest::SceneId;
use crate::events::FrameIndex;
use crate::frames_io::FramesWriteMode;
use crate::layout::{BufferLayout, FrameRegion};
use crate::manifest::InterruptionCause;
use crate::stream_record::StreamPassportRecord;

/// Поток кадров внутри сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneStream {
    /// Основная камера: то, что показывает видоискатель.
    Main,
    /// Вторая камера режима двух камер. Нумерация кадров у неё своя, шкала времени — общая.
    Secondary,
}

impl SceneStream {
    /// Все потоки; порядок задаёт и порядок кадров с одинаковой меткой времени при чтении двух потоков.
    pub const ALL: [Self; 2] = [Self::Main, Self::Secondary];
}

impl fmt::Display for SceneStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Main => "main",
            Self::Secondary => "secondary",
        })
    }
}

/// Сегмент: поток и порядковый номер внутри потока (с нуля). Печатается как `main-0003`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SegmentId {
    pub stream: SceneStream,
    pub number: u32,
}

impl SegmentId {
    /// Разбирает `main-0003` (имя файла без хвоста); `None` — это не имя сегмента.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (stream_name, number) = text.rsplit_once('-')?;
        let stream = SceneStream::ALL
            .into_iter()
            .find(|stream| stream.to_string() == stream_name)?;
        let id = Self {
            stream,
            number: number.parse().ok()?,
        };
        // Обратная сверка отсекает чужие записи того же номера: `main-3`, `main-+0003`.
        (id.to_string() == text).then_some(id)
    }
}

impl fmt::Display for SegmentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}-{:04}", self.stream, self.number)
    }
}

/// Почему начался сегмент.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SegmentOpening {
    /// Первый сегмент потока в сцене.
    StreamOpened,
    /// Поток камеры сменился: дальше другой паспорт и память алгоритмов начинается так же, как на телефоне.
    /// `frames_not_recorded_before` — кадры, которые рекордер уже принял от камеры, но при смене выбросил: «явный
    /// пропуск» вместо молчаливой дыры в номерах. `None` — таких кадров не было. Поле есть только у смены потока:
    /// другой сегмент по своей природе ничего не выбрасывает.
    StreamChanged {
        cause: InterruptionCause,
        #[serde(default)]
        frames_not_recorded_before: Option<FramesNotRecorded>,
    },
    /// Запись сняли с паузы. Поток камеры при этом не прерывался, паспорт прежний.
    Resumed {
        paused_at: BoottimeNanos,
        resumed_at: BoottimeNanos,
    },
    /// Прошлый файл кадров дорос до предела размера. Для камеры и алгоритмов этой границы нет (E68).
    FileSizeLimit,
}

/// Кадры, принятые от камеры и выброшенные рекордером при смене потока (объектива, перезапуске сессии).
///
/// Это НЕ конец сцены: смена потока — нормальная часть сцены, а память алгоритмов на ней и так начинается заново.
/// Но пропуск должен быть назван: журнал телефона по этим кадрам запись вёл, а в сцене их нет. Слово причины в
/// журнале — `stream_changed`, в сцене ту же причину несёт `opening.kind = stream_changed` сегмента.
///
/// `count` обычно равен размаху `first_sequence..=last_sequence`, но бывает меньше: кадр, не дождавшийся ответа камеры
/// до конца потока, номер получил, а в очередь рекордера не попал. Больше размаха он быть не может: такое описание
/// отвергается ([`InvalidFramesNotRecorded::CountExceedsSpan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramesNotRecorded {
    /// Сколько кадров выброшено.
    pub count: NonZeroU64,
    /// Номер первого выброшенного кадра камеры.
    pub first_sequence: FrameSequence,
    /// Номер последнего выброшенного кадра камеры.
    pub last_sequence: FrameSequence,
}

/// Описание выброшенных кадров противоречит само себе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidFramesNotRecorded {
    #[error("первый выброшенный кадр {first:?} позже последнего {last:?}")]
    FirstAfterLast { first: FrameSequence, last: FrameSequence },
    #[error("выброшено {count} кадров, а в номерах {first:?}..={last:?} их помещается {span}")]
    CountExceedsSpan {
        count: u64,
        first: FrameSequence,
        last: FrameSequence,
        span: u64,
    },
}

impl FramesNotRecorded {
    /// Собирает описание и проверяет его: номера по порядку и кадров не больше, чем номеров между ними.
    pub fn new(
        count: NonZeroU64,
        first_sequence: FrameSequence,
        last_sequence: FrameSequence,
    ) -> Result<Self, InvalidFramesNotRecorded> {
        let frames = Self {
            count,
            first_sequence,
            last_sequence,
        };
        frames.check()?;
        Ok(frames)
    }

    /// Проверка описания, прочитанного из файла: десериализация конструктор обходит.
    pub fn check(&self) -> Result<(), InvalidFramesNotRecorded> {
        let (first, last) = (self.first_sequence, self.last_sequence);
        if first > last {
            return Err(InvalidFramesNotRecorded::FirstAfterLast { first, last });
        }
        // `last >= first`, поэтому разность не отрицательна; размах «включительно» на единицу больше.
        let span = (last.0 - first.0).saturating_add(1);
        if self.count.get() > span {
            return Err(InvalidFramesNotRecorded::CountExceedsSpan {
                count: self.count.get(),
                first,
                last,
                span,
            });
        }
        Ok(())
    }

    /// Часть пропуска, которая не раньше кадра `from`; `None` — весь пропуск раньше. Нужна, когда сцена началась на
    /// кадре `from`: выброшенные до него кадры к сцене не относятся. Номера подряд, поэтому остаток — кадры от
    /// `max(first, from)` до `last`, но не больше исходного числа.
    pub fn clipped_from(self, from: FrameSequence) -> Option<Self> {
        if self.last_sequence < from {
            return None;
        }
        let first_sequence = self.first_sequence.max(from);
        let span = (self.last_sequence.0 - first_sequence.0).saturating_add(1);
        let count = NonZeroU64::new(span.min(self.count.get()))?;
        Some(Self {
            count,
            first_sequence,
            last_sequence: self.last_sequence,
        })
    }

    /// Часть пропуска раньше кадра `before`; `None` — весь пропуск не раньше. Нужна, когда сцена кончается на потерянном
    /// кадре `before`: выброшенные после него кадры в сцену уже не входили бы.
    pub fn clipped_before(self, before: FrameSequence) -> Option<Self> {
        let last_sequence = self.last_sequence.min(FrameSequence(before.0.checked_sub(1)?));
        if last_sequence < self.first_sequence {
            return None;
        }
        let span = (last_sequence.0 - self.first_sequence.0).saturating_add(1);
        let count = NonZeroU64::new(span.min(self.count.get()))?;
        Some(Self {
            count,
            first_sequence: self.first_sequence,
            last_sequence,
        })
    }

    /// Складывает с пропуском, случившимся позже, но до первого кадра нового потока (два прерывания подряд).
    /// Номера камеры растут, поэтому границы берутся крайние; число кадров — сумма.
    pub fn followed_by(self, later: Self) -> Self {
        let count = self.count.get().saturating_add(later.count.get());
        Self {
            // Сумма двух ненулевых не ноль; запасное значение лишь избавляет от `unwrap`.
            count: NonZeroU64::new(count).unwrap_or(NonZeroU64::MAX),
            first_sequence: self.first_sequence.min(later.first_sequence),
            last_sequence: self.last_sequence.max(later.last_sequence),
        }
    }
}

/// Как кадр лежит в файле. Новый способ (например, сжатие) добавится вариантом, а не новым форматом;
/// читатель, который его не знает, честно откажется читать заголовок сегмента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameEncoding {
    /// Байты буфера камеры как есть, без сжатия и перепаковки.
    AsIs,
}

/// Заголовок сегмента: всё, что нужно, чтобы прочитать его кадры без манифеста сцены.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentHeader {
    pub scene_id: SceneId,
    pub segment: SegmentId,
    /// Номер непрерывного потока внутри `segment.stream` (см. модуль).
    pub run: u32,
    pub opening: SegmentOpening,
    /// Номер первого кадра сегмента: нумерация кадров потока сквозная через все сегменты.
    pub first_frame: FrameIndex,
    pub passport: StreamPassportRecord,
    pub buffer: BufferLayout,
    /// Области кадра; сцена с телефона пишет одну — весь буфер.
    pub regions: Vec<FrameRegion>,
    pub frame_encoding: FrameEncoding,
    /// Полезные байты кадра: по ним считается сумма кадра.
    pub frame_bytes: u64,
    /// Кратность записи: размер блока накопителя при записи мимо кэша, иначе 1.
    pub record_alignment: u64,
    /// Шаг кадров в файле: `frame_bytes`, округлённые вверх до `record_alignment`, хвост — нули.
    pub frame_record_bytes: u64,
    pub write_mode: FramesWriteMode,
}

/// Первый и последний кадр сегмента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameSpan {
    pub first_sequence: FrameSequence,
    pub last_sequence: FrameSequence,
    pub first_timestamp: SensorTimestamp,
    pub last_timestamp: SensorTimestamp,
}

impl FrameSpan {
    pub(crate) fn extend(span: Option<Self>, sequence: FrameSequence, timestamp: SensorTimestamp) -> Self {
        match span {
            Some(span) => Self {
                last_sequence: sequence,
                last_timestamp: timestamp,
                ..span
            },
            None => Self {
                first_sequence: sequence,
                last_sequence: sequence,
                first_timestamp: timestamp,
                last_timestamp: timestamp,
            },
        }
    }
}

/// Строка о сегменте в итоговом манифесте: по ней читатель находит кадр, не открывая заголовки.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentFacts {
    pub segment: SegmentId,
    pub run: u32,
    pub opening: SegmentOpening,
    pub first_frame: FrameIndex,
    pub frames: u64,
    /// `None` — в сегменте нет ни одного кадра (сцену остановили сразу после границы).
    pub span: Option<FrameSpan>,
    /// Длина файла кадров: `frames × frame_record_bytes`.
    pub frames_file_bytes: u64,
    /// Сколько кадров потеряла камера внутри сегмента (сумма пометок, стоящих перед его кадрами).
    pub camera_lost_frames: u64,
}

impl SegmentFacts {
    /// Номер кадра сразу после сегмента.
    pub(crate) fn end_frame(&self) -> u64 {
        self.first_frame.0 + self.frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_name_parses_back_and_foreign_names_do_not() {
        let id = SegmentId {
            stream: SceneStream::Secondary,
            number: 12,
        };
        assert_eq!(id.to_string(), "secondary-0012");
        assert_eq!(SegmentId::parse("secondary-0012"), Some(id));
        for foreign in ["secondary-12", "main", "third-0001", "main-+001", "main-00x1", ""] {
            assert_eq!(SegmentId::parse(foreign), None, "«{foreign}»");
        }
    }
}
