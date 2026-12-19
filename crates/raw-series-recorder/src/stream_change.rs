//! Смена потока посреди сцены (объектив, перезапуск сессии): подготовка запроса к писателю.
//!
//! Стадия A видит новый паспорт потока на первом записываемом кадре. Здесь собирается всё, что нужно писателю
//! для нового сегмента: раскладка буфера, описание потока, описание новой камеры (если она ещё не записана).

use std::collections::HashSet;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};

use camera_contract::frame_passport::StreamPassport;
use camera_contract::raw_metadata::CameraDescriptionSource;
use frame_journal::record::{SceneJournalStream, SceneStreamChangeCause};
use raw_frame_stream::{RawFrameLease, StreamInterruption};
use raw_series::scene::{FramesNotRecorded, InvalidFramesNotRecorded, SceneStream, StreamSource};
use raw_series::{BufferLayout, FrameStager, InterruptionCause, RegionRequest};

use crate::ports::FrameBytesPort;
use crate::writer_commands::{CameraDescription, StreamChange};

/// Название области кадра: сцена с телефона пишет весь буфер целиком (FR68), область одна.
pub(crate) const WHOLE_BUFFER_REGION: &str = "full";

/// Области кадра сцены: весь буфер камеры одной областью.
pub(crate) fn whole_buffer_regions() -> Vec<RegionRequest> {
    vec![RegionRequest::whole_buffer(WHOLE_BUFFER_REGION)]
}

/// Поток для писателя: весь буфер камеры одной областью.
pub(crate) fn stream_source(passport: Arc<StreamPassport>, buffer: BufferLayout) -> StreamSource {
    StreamSource {
        passport,
        buffer,
        regions: whole_buffer_regions(),
    }
}

/// Имя файла описания камеры в сцене: идентификатор камеры как есть (формат сам проверит допустимость).
pub(crate) fn camera_name(passport: &StreamPassport) -> String {
    passport.camera.as_str().to_owned()
}

/// Что изменилось между прежним и новым потоком.
///
/// Очередь кадров этого не различает: переворот, холодная смена объектива и пересборка сессии для неё одинаковы («поток
/// кончился, потом начался»). Различает камера в паспорте. Тип один на манифест и журнал, чтобы их слова не разошлись.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamChangeKind {
    /// Камера другая: переворот или смена объектива.
    CameraSwitched,
    /// Камера та же, поток собран заново.
    StreamRestarted,
}

impl StreamChangeKind {
    pub(crate) fn between(previous: &StreamPassport, next: &StreamPassport) -> Self {
        if previous.camera == next.camera {
            Self::StreamRestarted
        } else {
            Self::CameraSwitched
        }
    }

    /// Причина сегмента в манифесте сцены.
    pub(crate) fn manifest_cause(self) -> InterruptionCause {
        match self {
            Self::CameraSwitched => InterruptionCause::CameraSwitched,
            Self::StreamRestarted => InterruptionCause::StreamRestarted,
        }
    }

    /// Причина события в журнале.
    pub(crate) fn journal_cause(self) -> SceneStreamChangeCause {
        match self {
            Self::CameraSwitched => SceneStreamChangeCause::CameraSwitched,
            Self::StreamRestarted => SceneStreamChangeCause::StreamRestarted,
        }
    }
}

/// Слово потока для журнала: то же, что у потока сцены.
pub(crate) fn journal_stream_of(stream: SceneStream) -> SceneJournalStream {
    match stream {
        SceneStream::Main => SceneJournalStream::Main,
        SceneStream::Secondary => SceneJournalStream::Secondary,
    }
}

/// Кадры, которые прерывание потока выбросило из очереди рекордера, словами формата сцены. `None` — очередь была пуста.
/// Номера называет сама очередь; противоречие в них — отказ, а не догадка.
pub(crate) fn frames_discarded_by(
    interruption: &StreamInterruption,
) -> Result<Option<FramesNotRecorded>, InvalidFramesNotRecorded> {
    interruption
        .discarded
        .map(|discarded| {
            let count = NonZeroU64::try_from(discarded.count).unwrap_or(NonZeroU64::MAX);
            FramesNotRecorded::new(count, discarded.first_sequence, discarded.last_sequence)
        })
        .transpose()
}

/// Запрос к писателю и то, что стадия A должна запомнить после успешной смены.
pub(crate) struct PreparedChange {
    pub(crate) layout: BufferLayout,
    pub(crate) passport: Arc<StreamPassport>,
    pub(crate) request: StreamChange,
    /// Сюда писатель положит подготовщик кадров новой раскладки.
    pub(crate) reply: Receiver<Result<FrameStager, String>>,
}

/// Не удалось подготовить смену: поток нельзя записать дальше, сцена кончается ошибкой записи.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("смена потока не подготовлена: {message}")]
pub(crate) struct ChangePreparationError {
    pub(crate) message: String,
}

/// Собирает запрос на смену потока по кадру нового потока. Описание камеры берётся, только если камера новая:
/// `known_cameras` — камеры, чьё описание уже лежит в сцене. `unrecorded` — кадры, выброшенные из очереди при смене:
/// они будут названы в заголовке нового сегмента.
pub(crate) fn prepare_change(
    stream: SceneStream,
    lease: &RawFrameLease,
    port: &dyn FrameBytesPort,
    descriptions: &dyn CameraDescriptionSource,
    known_cameras: &mut HashSet<String>,
    cause: InterruptionCause,
    unrecorded: Option<FramesNotRecorded>,
) -> Result<PreparedChange, ChangePreparationError> {
    let passport = Arc::clone(&lease.passport().stream);
    let layout = port
        .read_buffer_layout(lease)
        .map_err(|failure| ChangePreparationError {
            message: format!("раскладка буфера нового потока не прочитана: {}", failure.message),
        })?;
    let name = camera_name(&passport);
    let description = if known_cameras.contains(&name) {
        None
    } else {
        // Отказ источника — не повод бросать сцену: кадры важнее описания, но о пропуске говорим в лог.
        match descriptions.full_description(&passport.camera) {
            Ok(bytes) => {
                known_cameras.insert(name.clone());
                Some(CameraDescription { camera: name, bytes })
            }
            Err(error) => {
                tracing::error!(%error, "рекордер сцены: описание новой камеры не получено, сцена пойдёт без него");
                None
            }
        }
    };
    let (reply_to, reply) = sync_channel(1);
    let request = StreamChange {
        stream,
        source: stream_source(Arc::clone(&passport), layout),
        cause,
        unrecorded,
        description,
        reply: reply_to,
    };
    Ok(PreparedChange {
        layout,
        passport,
        request,
        reply,
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use camera_contract::frame_passport::FrameSequence;
    use raw_frame_stream::{DiscardedFrames, StreamInterruptionCause};

    use super::*;

    fn interruption(discarded: Option<DiscardedFrames>) -> StreamInterruption {
        StreamInterruption {
            cause: StreamInterruptionCause::StreamEnded,
            discarded,
        }
    }

    #[test]
    fn the_gap_keeps_the_numbers_named_by_the_queue_and_an_empty_queue_is_no_gap() {
        assert_eq!(frames_discarded_by(&interruption(None)), Ok(None));
        let discarded = DiscardedFrames {
            count: NonZeroUsize::new(2).expect("2 > 0"),
            first_sequence: FrameSequence(40),
            last_sequence: FrameSequence(42),
        };
        let gap = frames_discarded_by(&interruption(Some(discarded)))
            .expect("номера непротиворечивы")
            .expect("кадры выброшены");
        assert_eq!(gap.count.get(), 2, "кадр 41 в очереди не лежал");
        assert_eq!((gap.first_sequence.0, gap.last_sequence.0), (40, 42));
    }

    #[test]
    fn contradicting_numbers_are_an_error_not_a_guess() {
        let more_frames_than_numbers = DiscardedFrames {
            count: NonZeroUsize::new(4).expect("4 > 0"),
            first_sequence: FrameSequence(40),
            last_sequence: FrameSequence(41),
        };
        assert!(frames_discarded_by(&interruption(Some(more_frames_than_numbers))).is_err());
    }

    #[test]
    fn the_manifest_and_the_journal_call_the_same_change_by_the_same_word() {
        for kind in [StreamChangeKind::CameraSwitched, StreamChangeKind::StreamRestarted] {
            let manifest = serde_json::to_value(kind.manifest_cause()).expect("причина сериализуется");
            let journal = serde_json::to_value(kind.journal_cause()).expect("причина сериализуется");
            assert_eq!(manifest["kind"], journal, "{kind:?}: сверка на ПК сравнивает слова");
        }
    }

    #[test]
    fn journal_stream_words_follow_the_scene_streams() {
        assert_eq!(journal_stream_of(SceneStream::Main), SceneJournalStream::Main);
        assert_eq!(journal_stream_of(SceneStream::Secondary), SceneJournalStream::Secondary);
    }
}
