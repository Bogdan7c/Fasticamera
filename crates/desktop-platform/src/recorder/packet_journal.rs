//! Запись `encoder_output` журнала «чёрный ящик» (слой Speed & Encoder). На телефоне её отдаёт Kotlin из потока слива
//! кодера, на ПК — сессия, в тот момент, когда пакет забирает муксер приложения.
//!
//! Чего на ПК нет (слив кодера, освобождение буфера, очередь записи) — тех полей в записи нет; нулей вместо них не
//! пишется. Время берётся из порта часов приложения, поэтому в пошаговом прогоне это время сцены.

use frame_journal::JournalSink;
use frame_journal::record::{EncoderOutputRecord, EncoderWriteMode, MuxerBackend, SpeedEncoderRecord};
use shell_contract::time_source::SharedTimeSource;
use shell_contract::video_recorder::{PacketJournalBackend, VideoRecorderSpec};

/// Куда писать и по каким часам.
#[derive(Clone)]
pub(super) struct JournalPorts {
    pub sink: JournalSink,
    pub time: SharedTimeSource,
}

/// Журнал пакетов одной записи.
pub(super) struct PacketJournal {
    ports: JournalPorts,
    backend: MuxerBackend,
    previous_ns: Option<i64>,
}

impl PacketJournal {
    /// `None` — приложение не просило времён пакетов для этой записи.
    pub(super) fn of(ports: Option<&JournalPorts>, spec: &VideoRecorderSpec) -> Option<Self> {
        let ports = ports.filter(|_| spec.packet_journal.writes_timing())?;
        Some(Self {
            ports: ports.clone(),
            backend: match spec.packet_journal_backend {
                PacketJournalBackend::SystemMp4 => MuxerBackend::SystemMp4,
                PacketJournalBackend::RustMov => MuxerBackend::RustMov,
                PacketJournalBackend::RustMp4 => MuxerBackend::RustMp4,
            },
            previous_ns: None,
        })
    }

    /// Пакет кадра отдан муксеру.
    pub(super) fn handed_over(&mut self, raw_pts_us: i64) {
        let dequeued_ns = match self.ports.time.boottime() {
            Ok(now) => now.as_nanos(),
            Err(error) => {
                tracing::warn!(target: "desktop_platform::recorder", %error, "пакет не попал в журнал: нет времени");
                return;
            }
        };
        let dequeue_wait_ns = self
            .previous_ns
            .replace(dequeued_ns)
            .map(|previous| u64::try_from(dequeued_ns.saturating_sub(previous)).unwrap_or(0));
        let record = EncoderOutputRecord {
            backend: self.backend,
            write_mode: EncoderWriteMode::Decoupled,
            raw_pts_us,
            dequeued_ns,
            dequeue_wait_ns,
            drain: None,
            handoff_wait_ns: None,
            queue_depth: None,
        };
        self.ports
            .sink
            .emit_speed_encoder(|| SpeedEncoderRecord::EncoderOutput(record));
    }
}
