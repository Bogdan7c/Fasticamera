//! Буфер строк журнала и запись в файл. Дженерик по `Write`, чтобы сбой записи проверялся без настоящего диска.
//!
//! Строки копятся в памяти потока записи и уходят в файл одним `write_all` при сбросе: тем самым «сброс на диск»
//! (до `fsync` дело не доходит) происходит не реже периода из конфига, а число системных вызовов мало.

use std::io::{ErrorKind, Write};
use std::time::{Duration, Instant};

use crate::record::{StampedRecord, append_json_line};

/// Сколько байт копим до принудительного сброса (память потока записи ограничена при любой нагрузке).
const MAX_PENDING_BYTES: usize = 64 * 1024;

/// Что стало с записью, которую просили добавить в буфер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppendOutcome {
    /// Строка в буфере, на диск уйдёт при сбросе.
    Queued,
    /// Запись потеряна: файл уже сломан или запись не сериализуется.
    Lost,
}

/// Сброс не удался: записи, лежавшие в буфере, потеряны.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlushFailure {
    pub kind: ErrorKind,
    /// Сколько строк записей (не заголовка и не итога) пропало вместе с буфером.
    pub lost_records: u64,
}

pub(crate) struct LineSink<W: Write> {
    writer: W,
    pending: Vec<u8>,
    pending_records: u64,
    /// С какого момента в буфере лежит несброшенное: по нему считается срок сброса.
    oldest_pending_since: Option<Instant>,
    /// Первый сбой записи; после него в файл больше не пишем (всё считается потерянным).
    failure: Option<ErrorKind>,
}

impl<W: Write> LineSink<W> {
    pub(crate) fn new(writer: W) -> Self {
        Self {
            writer,
            pending: Vec::new(),
            pending_records: 0,
            oldest_pending_since: None,
            failure: None,
        }
    }

    pub(crate) fn has_failed(&self) -> bool {
        self.failure.is_some()
    }

    /// Добавляет в буфер строку записи.
    pub(crate) fn append_record(&mut self, stamped: &StampedRecord) -> AppendOutcome {
        if self.has_failed() {
            return AppendOutcome::Lost;
        }
        if let Err(error) = append_json_line(stamped, &mut self.pending) {
            // Сериализация записей фиксированной формы не падает; если упала — запись считается потерянной, но видна.
            tracing::warn!(%error, kind = stamped.record.kind_name(), "frame-journal: record is not serializable, dropped");
            return AppendOutcome::Lost;
        }
        self.pending_records += 1;
        self.mark_pending();
        AppendOutcome::Queued
    }

    /// Добавляет в буфер готовые байты (заголовок, итог): это не «записи» журнала и в учёте потерь не участвуют.
    pub(crate) fn append_raw(&mut self, bytes: &[u8]) {
        if self.has_failed() {
            return;
        }
        self.pending.extend_from_slice(bytes);
        self.mark_pending();
    }

    fn mark_pending(&mut self) {
        self.oldest_pending_since.get_or_insert_with(Instant::now);
    }

    /// Буфер разросся до предела и его пора сбросить независимо от таймера.
    pub(crate) fn is_over_size_limit(&self) -> bool {
        self.pending.len() >= MAX_PENDING_BYTES
    }

    /// Несброшенное лежит дольше `interval`.
    pub(crate) fn is_flush_due(&self, interval: Duration) -> bool {
        self.oldest_pending_since
            .is_some_and(|since| since.elapsed() >= interval)
    }

    /// Пишет буфер в файл (`write`, без `fsync`). После сбоя файл считается сломанным.
    pub(crate) fn flush(&mut self) -> Result<(), FlushFailure> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let result = self.writer.write_all(&self.pending).and_then(|()| self.writer.flush());
        let lost_records = self.pending_records;
        self.pending.clear();
        self.pending_records = 0;
        self.oldest_pending_since = None;
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.failure = Some(error.kind());
                Err(FlushFailure {
                    kind: error.kind(),
                    lost_records,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::record::{ActionRecord, BaseRecord};

    fn record() -> StampedRecord {
        StampedRecord {
            timestamp_ns: 5,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(1),
            record: BaseRecord::Action(ActionRecord::PhotoInRecording).into(),
        }
    }

    /// Писатель, который падает на первой же записи.
    struct BrokenWriter;
    impl Write for BrokenWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(ErrorKind::StorageFull, "disk full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_reach_the_writer_only_on_flush() {
        let mut sink = LineSink::new(Vec::<u8>::new());
        assert_eq!(sink.append_record(&record()), AppendOutcome::Queued);
        assert!(sink.writer.is_empty(), "до сброса в файл ничего не уходит");
        sink.flush().unwrap();
        assert_eq!(
            String::from_utf8(sink.writer.clone()).unwrap(),
            "{\"t\":5,\"n\":1,\"k\":\"action\",\"action\":\"photo_in_recording\"}\n"
        );
        assert!(!sink.is_flush_due(Duration::ZERO), "после сброса несброшенного нет");
    }

    #[test]
    fn failed_flush_reports_lost_records_and_later_records_are_lost_too() {
        let mut sink = LineSink::new(BrokenWriter);
        sink.append_raw(b"header\n");
        assert_eq!(sink.append_record(&record()), AppendOutcome::Queued);
        assert_eq!(sink.append_record(&record()), AppendOutcome::Queued);
        let failure = sink.flush().unwrap_err();
        assert_eq!(
            failure,
            FlushFailure {
                kind: ErrorKind::StorageFull,
                lost_records: 2
            }
        );
        assert!(sink.has_failed());
        assert_eq!(sink.append_record(&record()), AppendOutcome::Lost);
        assert_eq!(sink.flush(), Ok(()), "второй сбой не сообщается: файл уже сломан");
    }

    #[test]
    fn flush_becomes_due_after_the_interval() {
        let mut sink = LineSink::new(Vec::<u8>::new());
        assert!(!sink.is_flush_due(Duration::ZERO), "пустой буфер сбрасывать не нужно");
        sink.append_record(&record());
        assert!(sink.is_flush_due(Duration::ZERO));
        assert!(!sink.is_flush_due(Duration::from_secs(3600)));
    }
}
