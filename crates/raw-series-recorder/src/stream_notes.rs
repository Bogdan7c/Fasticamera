//! Что поток кадров сцены говорит журналу: потерянный кадр, выброшенные кадры, смена и конец потока.
//!
//! Здесь только слова: решение, что кадр потерян или поток сменился, принимает [`crate::stream_worker`], а этот модуль
//! переводит его в события журнала. Журнал о формате сцены не знает, поэтому словари переводятся явно.

use camera_contract::frame_passport::RawFramePassport;
use frame_journal::record::{BaseRecord, EventRecord, SceneFrameMark, SceneFrameNotRecordedReason, SceneStreamChange};
use raw_series::SkipReason;
use raw_series::scene::{FramesNotRecorded, SceneStream};

use crate::shared::SceneShared;
use crate::stream_change::{StreamChangeKind, journal_stream_of};

/// Голос одного потока сцены в журнале.
#[derive(Clone, Copy)]
pub(crate) struct StreamNotes<'a> {
    shared: &'a SceneShared,
    stream: SceneStream,
}

impl<'a> StreamNotes<'a> {
    pub(crate) fn new(shared: &'a SceneShared, stream: SceneStream) -> Self {
        Self { shared, stream }
    }

    fn say(&self, event: impl FnOnce() -> EventRecord) {
        self.shared.journal.emit_base(|| BaseRecord::Event(event()));
    }

    /// Рекордер не записал кадр `frame`: на нём сцена кончается.
    pub(crate) fn frame_lost(&self, frame: SceneFrameMark, reason: SkipReason) {
        let reason = match reason {
            SkipReason::BufferReadFailed => SceneFrameNotRecordedReason::BufferReadFailed,
            // Остальные причины — «рекордер не принял кадр в очередь».
            SkipReason::QueueOverflow | SkipReason::WriteFailed | SkipReason::OutOfSpace => {
                SceneFrameNotRecordedReason::QueueOverflow
            }
        };
        self.say(|| {
            EventRecord::scene_frame_not_recorded(journal_stream_of(self.stream), frame.seq, frame.sensor_ns, reason)
        });
    }

    /// Смена потока выбросила принятые кадры из очереди рекордера.
    pub(crate) fn frames_discarded(&self, gap: FramesNotRecorded) {
        self.say(|| {
            EventRecord::scene_frames_discarded(
                journal_stream_of(self.stream),
                gap.first_sequence.0,
                gap.last_sequence.0,
                gap.count.get(),
                SceneFrameNotRecordedReason::StreamChanged,
            )
        });
    }

    /// Поток сменился посреди сцены: сначала выброшенные кадры (если были), затем сам стык. `last` — последний записанный
    /// кадр прежнего потока; без него стыка нет — сцена просто начинается на новой камере.
    pub(crate) fn stream_changed(
        &self,
        kind: StreamChangeKind,
        last: Option<SceneFrameMark>,
        first: &RawFramePassport,
        unrecorded: Option<FramesNotRecorded>,
    ) {
        if let Some(gap) = unrecorded {
            self.frames_discarded(gap);
        }
        let Some(last) = last else {
            return;
        };
        self.say(|| {
            EventRecord::scene_stream_changed(SceneStreamChange::new(
                journal_stream_of(self.stream),
                kind.journal_cause(),
                first.stream.camera.as_str(),
                last,
                SceneFrameMark {
                    seq: first.sequence.0,
                    sensor_ns: first.sensor_timestamp.as_nanos(),
                },
                unrecorded.map_or(0, |gap| u32::try_from(gap.count.get()).unwrap_or(u32::MAX)),
            ))
        });
    }

    /// Поток второй камеры кончился и не вернулся, сцена идёт дальше без него.
    pub(crate) fn stream_ended(&self, last: Option<SceneFrameMark>) {
        self.say(|| EventRecord::scene_stream_ended(journal_stream_of(self.stream), last));
    }
}
