//! Одна запись журнала: открытый файл, заголовок, поток строк, итог.
//!
//! Файл принадлежит потоку записи и под замком не лежит: ни один продюсер до него не дотягивается.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::command::BeginRequest;
use super::counters::RecordingCounters;
use super::header::{Header, HeaderApp, HeaderMode, SCHEMA_VERSION, SceneHeader};
use super::line_sink::{AppendOutcome, FlushFailure, LineSink};
use crate::config::JournalConfig;
use crate::layer::JournalLayer;
use crate::loss::LossTally;
use crate::ordinal::JournalOrdinal;
use crate::outcome::{IoStage, JournalFailure, RecordingSummary};
use crate::record::{LossLane, PACE_RECORDS_VERSION, StampedRecord, append_json_line};
use crate::recording::RecordingSubject;

pub(crate) struct RecordingSession<W: Write> {
    sink: LineSink<W>,
    path: PathBuf,
    counters: RecordingCounters,
    prehistory_records: u64,
}

impl<W: Write> RecordingSession<W> {
    /// Пишет в файл заголовок и предысторию и сразу сбрасывает на диск: когда вызывающий получит подтверждение,
    /// заголовок уже лежит в файле.
    pub(crate) fn start(
        writer: W,
        path: PathBuf,
        request: &BeginRequest,
        config: &JournalConfig,
        prehistory: Vec<StampedRecord>,
    ) -> Result<Self, JournalFailure> {
        let mut counters = RecordingCounters::default();
        let (prehistory_lines, prehistory_records) = serialize_prehistory(prehistory, &mut counters);

        let (mode, video, scene) = match &request.start.subject {
            RecordingSubject::Run => (HeaderMode::Run, None, None),
            RecordingSubject::Video(video) => (HeaderMode::Video, Some(video), None),
            RecordingSubject::Scene(scene_id) => (
                HeaderMode::Scene,
                None,
                Some(SceneHeader {
                    scene_id: scene_id.as_str(),
                }),
            ),
        };
        let header = Header {
            k: "header",
            schema: SCHEMA_VERSION,
            app: HeaderApp::new(&request.start.app, request.build_revision.as_deref()),
            simulator: request.simulator.as_ref(),
            device: &request.start.device,
            mode,
            video,
            scene,
            layers: request.layers.names(),
            summary_grid: request.summary_grid,
            stab_full_grid: request.warp_grid.is_full() && request.layers.contains(JournalLayer::Stabilization),
            config,
            started_ns: request.started_ns,
            started_unix_ms: request.started_unix_ms,
            prehistory_records,
            settings: &request.start.settings,
            thermal_at_start: request.start.thermal_at_start,
            power_at_start: request.start.power_at_start,
            performance_hint: request.start.performance_hint,
            pace_records: PACE_RECORDS_VERSION,
        };
        let mut header_line = serde_json::to_vec(&header).map_err(|error| {
            tracing::warn!(%error, "frame-journal: header is not serializable");
            JournalFailure::Io {
                stage: IoStage::WriteHeader,
                kind: std::io::ErrorKind::InvalidData,
            }
        })?;
        header_line.push(b'\n');

        let mut sink = LineSink::new(writer);
        sink.append_raw(&header_line);
        sink.append_raw(&prehistory_lines);
        sink.flush().map_err(|failure| {
            tracing::warn!(path = %path.display(), kind = ?failure.kind, "frame-journal: cannot write journal header");
            JournalFailure::Io {
                stage: IoStage::WriteHeader,
                kind: failure.kind,
            }
        })?;
        Ok(Self {
            sink,
            path,
            counters,
            prehistory_records,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Принимает запись потока: в буфер файла или, если файл сломан, в потери.
    pub(crate) fn accept(&mut self, stamped: &StampedRecord) {
        match self.sink.append_record(stamped) {
            AppendOutcome::Queued => self.counters.note_written(&stamped.record),
            AppendOutcome::Lost => self.counters.note_lost(1),
        }
        if self.sink.is_over_size_limit() {
            self.flush_now();
        }
    }

    /// Записывает потерю: считает `count` потерянных и (если файл жив) пишет событие `journal_records_lost`
    /// с пометкой полосы, в которой записи пропали.
    pub(crate) fn report_lost(&mut self, tally: LossTally, lane: LossLane, now_ns: u64, ordinal: JournalOrdinal) {
        self.counters.note_lost(tally.count);
        // Событие о потере — тоже запись: сломанный файл его не примет, но потеря уже посчитана выше.
        let stamped = StampedRecord::records_lost(tally, lane, now_ns, ordinal);
        if self.sink.append_record(&stamped) == AppendOutcome::Queued {
            self.counters.note_written(&stamped.record);
        }
    }

    /// Сбрасывает буфер в файл, если несброшенное лежит дольше `interval`.
    pub(crate) fn flush_if_due(&mut self, interval: Duration) {
        if self.sink.is_flush_due(interval) {
            self.flush_now();
        }
    }

    /// Сбрасывает буфер в файл сейчас. Сбой записи считается потерей буфера и один раз попадает в лог.
    pub(crate) fn flush_now(&mut self) {
        if let Err(FlushFailure { kind, lost_records }) = self.sink.flush() {
            tracing::warn!(path = %self.path.display(), ?kind, lost_records, "frame-journal: journal write failed, later records are lost");
            self.counters.revoke_written(lost_records);
        }
    }

    /// Штатный конец: итог, сброс, закрытие файла (файл закрывается при выходе `self` из области видимости).
    pub(crate) fn finish(mut self, ended_ns: u64) -> RecordingSummary {
        match serde_json::to_vec(&self.counters.footer(ended_ns)) {
            Ok(mut footer_line) => {
                footer_line.push(b'\n');
                self.sink.append_raw(&footer_line);
            }
            Err(error) => tracing::warn!(%error, "frame-journal: footer is not serializable"),
        }
        self.flush_now();
        RecordingSummary {
            path: self.path,
            records_written: self.counters.records_written(),
            records_lost: self.counters.records_lost(),
            prehistory_records: self.prehistory_records,
            write_failed: self.sink.has_failed(),
        }
    }

    /// Остановка без итога (служба закрыта посреди записи): записанное сбрасывается, журнал остаётся оборванным.
    pub(crate) fn close_without_footer(mut self) {
        self.flush_now();
    }
}

/// Сериализует предысторию в одну порцию байт; возвращает порцию и число записанных в неё записей.
/// Запись, которая не сериализовалась, не пропадает молча: она считается потерянной.
fn serialize_prehistory(prehistory: Vec<StampedRecord>, counters: &mut RecordingCounters) -> (Vec<u8>, u64) {
    let mut lines = Vec::new();
    let mut records = 0;
    for stamped in &prehistory {
        match append_json_line(stamped, &mut lines) {
            Ok(()) => {
                counters.note_written(&stamped.record);
                records += 1;
            }
            Err(error) => {
                tracing::warn!(%error, "frame-journal: prehistory record is not serializable, dropped");
                counters.note_lost(1);
            }
        }
    }
    (lines, records)
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};

    use super::*;
    use crate::layer::{LayerSet, WarpGridDetail};
    use crate::record::LostRecordsDetail;
    use crate::record::{ActionRecord, BaseRecord};
    use crate::recording::{
        AppInfo, DeviceInfo, JournalStartDetails, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo,
    };
    use crate::summary::JournalSummaryGrid;

    /// Писатель, который складывает байты в общий буфер и по сигналу начинает падать.
    #[derive(Clone)]
    struct FlakyWriter {
        written: Arc<Mutex<Vec<u8>>>,
        broken: Arc<AtomicBool>,
    }

    impl FlakyWriter {
        fn new(broken: bool) -> Self {
            Self {
                written: Arc::default(),
                broken: Arc::new(AtomicBool::new(broken)),
            }
        }
    }

    impl Write for FlakyWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.broken.load(Ordering::SeqCst) {
                return Err(io::Error::new(ErrorKind::StorageFull, "disk full"));
            }
            self.written.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn request() -> BeginRequest {
        let (reply, _answer) = mpsc::sync_channel(1);
        BeginRequest {
            build_revision: None,
            simulator: None,
            start: JournalStartDetails::from(RecordingJournalStart {
                app: AppInfo {
                    version: "1".to_owned(),
                    build_type: "debug".to_owned(),
                },
                device: DeviceInfo { model: "m".to_owned() },
                mode: RecordingMode::Video,
                video: VideoInfo {
                    file_name: "a.mov".to_owned(),
                    container: "mov".to_owned(),
                    muxer_backend: "rust_mov".to_owned(),
                    width: 1,
                    height: 1,
                    fps: 30.0,
                    codec: "hevc".to_owned(),
                    dynamic_range: "sdr".to_owned(),
                    stabilization: "off".to_owned(),
                },
                settings: SettingsSnapshot::new(),
                thermal_at_start: None,
                power_at_start: None,
                performance_hint: None,
            }),
            layers: LayerSet::empty(),
            summary_grid: JournalSummaryGrid::DEFAULT,
            warp_grid: WarpGridDetail::SummaryOnly,
            started_ns: 10,
            started_unix_ms: None,
            reply,
        }
    }

    fn record(timestamp_ns: u64) -> StampedRecord {
        StampedRecord {
            timestamp_ns,
            ordinal: JournalOrdinal::from_raw(timestamp_ns),
            record: BaseRecord::Action(ActionRecord::PhotoInRecording).into(),
        }
    }

    #[test]
    fn header_write_failure_is_reported_with_its_stage() {
        let writer = FlakyWriter::new(true);
        let result = RecordingSession::start(writer, "x".into(), &request(), &JournalConfig::default(), Vec::new());
        assert!(
            matches!(
                result,
                Err(JournalFailure::Io {
                    stage: IoStage::WriteHeader,
                    kind: ErrorKind::StorageFull
                })
            ),
            "{:?}",
            result.err()
        );
    }

    #[test]
    fn write_failure_mid_recording_turns_later_records_into_counted_losses() {
        let writer = FlakyWriter::new(false);
        let broken = Arc::clone(&writer.broken);
        let mut session =
            RecordingSession::start(writer, "x".into(), &request(), &JournalConfig::default(), Vec::new()).unwrap();

        session.accept(&record(20));
        session.accept(&record(21));
        broken.store(true, Ordering::SeqCst);
        session.flush_now(); // буфер из двух записей пропал вместе со сбоем
        session.accept(&record(22)); // файл уже сломан: запись потеряна, но посчитана

        let summary = session.finish(100);
        assert!(summary.write_failed);
        assert_eq!(
            summary.records_written, 0,
            "записи, пропавшие при сбросе, не считаются записанными"
        );
        assert_eq!(summary.records_lost, 3);
    }

    #[test]
    fn healthy_session_writes_header_prehistory_records_and_footer_in_order() {
        let writer = FlakyWriter::new(false);
        let written = Arc::clone(&writer.written);
        let mut session = RecordingSession::start(
            writer,
            "x".into(),
            &request(),
            &JournalConfig::default(),
            vec![record(1)],
        )
        .unwrap();
        session.accept(&record(20));
        session.report_lost(
            LossTally {
                count: 4,
                detail: LostRecordsDetail::none(),
            },
            LossLane::Base,
            30,
            JournalOrdinal::from_raw(30),
        );
        let summary = session.finish(100);

        let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        let lines: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let kinds: Vec<&str> = lines.iter().map(|line| line["k"].as_str().unwrap()).collect();
        assert_eq!(kinds, vec!["header", "action", "action", "event", "footer"]);
        assert_eq!(lines[0]["prehistory_records"], 1);
        assert_eq!(lines[3]["event"], "journal_records_lost");
        assert_eq!(lines[3]["count"], 4);
        assert_eq!(lines[4]["records_lost"], 4);
        assert_eq!(lines[4]["counts"], serde_json::json!({"action": 2, "event": 1}));
        assert_eq!(lines[4]["events"], serde_json::json!({"journal_records_lost": 1}));
        assert_eq!(summary.records_written, 3);
        assert_eq!(summary.records_lost, 4);
        assert!(!summary.write_failed);
    }
}
