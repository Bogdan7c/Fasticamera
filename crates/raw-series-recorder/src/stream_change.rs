//! Смена потока посреди сцены (объектив, перезапуск сессии): подготовка запроса к писателю.
//!
//! Стадия A видит новый паспорт потока на первом записываемом кадре. Здесь собирается всё, что нужно писателю
//! для нового сегмента: раскладка буфера, описание потока, описание новой камеры (если она ещё не записана).

use std::collections::HashSet;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};

use camera_contract::frame_passport::FrameSequence;
use camera_contract::frame_passport::StreamPassport;
use camera_contract::raw_metadata::CameraDescriptionSource;
use frame_journal::record::SceneJournalStream;
use raw_frame_stream::{RawFrameLease, StreamInterruption, StreamInterruptionCause};
use raw_series::scene::{FramesNotRecorded, SceneStream, StreamSource};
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

/// Причина смены потока для манифеста: что рассказало прерывание потока.
pub(crate) fn interruption_cause_of(cause: StreamInterruptionCause) -> InterruptionCause {
    match cause {
        StreamInterruptionCause::StreamRestarted => InterruptionCause::StreamRestarted,
        StreamInterruptionCause::StreamEnded => InterruptionCause::CameraDisconnected,
        StreamInterruptionCause::StandbyPromoted => InterruptionCause::CameraSwitched,
    }
}

/// Слово потока для журнала: то же, что у потока сцены.
pub(crate) fn journal_stream_of(stream: SceneStream) -> SceneJournalStream {
    match stream {
        SceneStream::Main => SceneJournalStream::Main,
        SceneStream::Secondary => SceneJournalStream::Secondary,
    }
}

/// Прерывание потока говорит, что кадры в очереди были, но не называет их номеров: так не бывает у исправной очереди,
/// и молча терять номера нельзя (пропуск должен быть назван).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "прерывание потока выбросило {discarded_in_queue} кадров, а номера назвать нельзя (последний принятый: {last_sequence:?})"
)]
pub(crate) struct DiscardedFramesUnnamed {
    pub(crate) discarded_in_queue: usize,
    pub(crate) last_sequence: Option<FrameSequence>,
}

/// Кадры, которые прерывание потока выбросило из очереди рекордера. `None` — очередь была пуста.
///
/// Номера принятых очередью кадров идут подряд (камера не тратит номер на кадр, которого не отдала), а очередь отдаёт
/// их по порядку: выброшенные — это последние `discarded_in_queue` номеров до `last_sequence`.
pub(crate) fn frames_discarded_by(
    interruption: &StreamInterruption,
) -> Result<Option<FramesNotRecorded>, DiscardedFramesUnnamed> {
    let unnamed = DiscardedFramesUnnamed {
        discarded_in_queue: interruption.discarded_in_queue,
        last_sequence: interruption.last_sequence,
    };
    let Some(count) = NonZeroU64::new(interruption.discarded_in_queue as u64) else {
        return Ok(None);
    };
    let last = interruption.last_sequence.ok_or(unnamed)?;
    // Номеров должно хватать на все выброшенные кадры; иначе очередь противоречит сама себе.
    let first = FrameSequence(last.0.checked_sub(count.get() - 1).ok_or(unnamed)?);
    FramesNotRecorded::new(count, first, last)
        .map(Some)
        .map_err(|_contradiction| unnamed)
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
    use super::*;

    fn interruption(discarded_in_queue: usize, last_sequence: Option<u64>) -> StreamInterruption {
        StreamInterruption {
            cause: StreamInterruptionCause::StreamRestarted,
            discarded_in_queue,
            last_sequence: last_sequence.map(FrameSequence),
        }
    }

    #[test]
    fn discarded_frames_are_the_last_numbers_before_the_last_accepted_one() {
        let named = frames_discarded_by(&interruption(3, Some(42))).expect("номера названы");
        let named = named.expect("кадры выброшены");
        assert_eq!(named.count.get(), 3);
        assert_eq!((named.first_sequence.0, named.last_sequence.0), (40, 42));

        let single = frames_discarded_by(&interruption(1, Some(7)))
            .expect("ok")
            .expect("кадр");
        assert_eq!((single.first_sequence.0, single.last_sequence.0), (7, 7));
        let from_zero = frames_discarded_by(&interruption(3, Some(2)))
            .expect("ok")
            .expect("кадры");
        assert_eq!(from_zero.first_sequence.0, 0, "счёт с нуля: ровно три номера 0..=2");
    }

    #[test]
    fn empty_queue_names_nothing_and_an_impossible_queue_is_an_error_not_a_guess() {
        assert_eq!(frames_discarded_by(&interruption(0, Some(42))), Ok(None));
        assert_eq!(frames_discarded_by(&interruption(0, None)), Ok(None));
        for impossible in [interruption(2, None), interruption(4, Some(2))] {
            assert_eq!(
                frames_discarded_by(&impossible),
                Err(DiscardedFramesUnnamed {
                    discarded_in_queue: impossible.discarded_in_queue,
                    last_sequence: impossible.last_sequence,
                }),
                "{impossible:?}"
            );
        }
    }

    #[test]
    fn journal_stream_words_follow_the_scene_streams() {
        assert_eq!(journal_stream_of(SceneStream::Main), SceneJournalStream::Main);
        assert_eq!(journal_stream_of(SceneStream::Secondary), SceneJournalStream::Secondary);
    }

    #[test]
    fn interruption_causes_map_to_manifest_causes() {
        assert_eq!(
            interruption_cause_of(StreamInterruptionCause::StreamRestarted),
            InterruptionCause::StreamRestarted
        );
        assert_eq!(
            interruption_cause_of(StreamInterruptionCause::StreamEnded),
            InterruptionCause::CameraDisconnected
        );
        assert_eq!(
            interruption_cause_of(StreamInterruptionCause::StandbyPromoted),
            InterruptionCause::CameraSwitched
        );
    }
}
