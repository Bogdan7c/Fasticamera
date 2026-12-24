//! Подставная сессия кодера: «железный кодер» стенда. На каждый показ подставного приёмника (`EncoderLog.presented`)
//! выдаёт по одному пакету настоящего HEVC с меткой `pts_ns / 1000` мкс, как `MediaCodec` выдаёт пакет на кадр,
//! принятый его `Surface`. Пакеты уходят в НАСТОЯЩИЙ `MovActiveEncoder` (поток `fasticamera-video-mux`).
//!
//! Слив кодера на телефоне (Kotlin) журналирует каждый выданный пакет записью `encoder_output` слоя «Speed & Encoder».
//! На ПК слива нет, и эту запись отдаёт сама подставная сессия в момент выдачи пакета потоку записи
//! ([`PacketsFromEncoderLog::with_drain_journal`]): без неё инструмент не построил бы цепочку «показ -> пакет -> запись».

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use frame_journal::record::{
    EncoderDrainTimings, EncoderOutputRecord, EncoderWriteMode, MuxerBackend, SpeedEncoderRecord,
};
use frame_journal::{JournalSink, boottime_ns};
use shell_contract::surface::NativeSurface;
use shell_contract::video_recorder::{
    VideoEncodedPacket, VideoPacketPoll, VideoPauseUpdate, VideoRecorderFailure, VideoRecorderRuntimeState,
    VideoRecorderSession, VideoRecorderStats,
};

use super::hevc::HevcClip;
use crate::video_path_rig::EncoderLog;
use crate::video_path_rig::writer_backpressure::PacketsTakenByWriter;

/// Сколько нс в мкс: метка пакета кодера — микросекунды, метка показа — наносекунды.
const NANOS_PER_MICRO: i64 = 1_000;

/// Сколько спать, когда нового показа ещё нет: муксер опрашивает сессию в цикле.
const IDLE_POLL_SLEEP: Duration = Duration::from_millis(2);

/// Состояние выдачи: конфигурация уходит первой, дальше по пакету на показ.
#[derive(Default)]
struct EmissionState {
    parameter_sets_sent: bool,
    packets_emitted: usize,
}

/// Сессия, выдающая пакеты по журналу показов подставного кодера.
pub struct PacketsFromEncoderLog {
    clip: Arc<HevcClip>,
    presented_log: Arc<Mutex<EncoderLog>>,
    output_file: Option<File>,
    output_path: PathBuf,
    emission: Mutex<EmissionState>,
    /// Взводится муксером при остановке записи: после него пакеты кончаются концом потока.
    end_of_stream_signaled: AtomicBool,
    /// Сколько пакетов кадров поток записи уже забрал (`poll_video_packet`): по нему приёмник кодера решает, не занят ли
    /// кодер (обратное давление записи, `UnmergedPacketLimit`).
    packets_taken: PacketsTakenByWriter,
    /// Приёмник журнала для записей `encoder_output` (модель слива Kotlin); `None` — журнала нет.
    drain_journal: Option<JournalSink>,
}

impl PacketsFromEncoderLog {
    /// `output_path` — файл `.mov`, который муксер получит как выходной дескриптор.
    pub fn new(clip: Arc<HevcClip>, presented_log: Arc<Mutex<EncoderLog>>, output_path: PathBuf) -> Self {
        let output_file = File::create(&output_path).expect("выходной файл создаётся");
        Self {
            clip,
            presented_log,
            output_file: Some(output_file),
            output_path,
            emission: Mutex::new(EmissionState::default()),
            end_of_stream_signaled: AtomicBool::new(false),
            packets_taken: PacketsTakenByWriter::default(),
            drain_journal: None,
        }
    }

    /// Подключает журнал: каждый выданный пакет кадра получает запись `encoder_output` (если слой включён).
    pub fn with_drain_journal(mut self, journal: JournalSink) -> Self {
        self.drain_journal = Some(journal);
        self
    }

    /// Счётчик забранных потоком записи пакетов (общий с приёмником кодера, если стенд включил обратное давление).
    pub fn packets_taken(&self) -> PacketsTakenByWriter {
        self.packets_taken.clone()
    }

    /// Отдаёт пакет потоку записи и отмечает его в счётчике (конфигурация кодека — не кадр, её не считаем).
    fn hand_over(&self, packet: VideoEncodedPacket) -> VideoPacketPoll {
        if !packet.is_config {
            self.packets_taken.note_packet_taken();
            self.journal_encoder_output(packet.pts_us);
        }
        VideoPacketPoll::Packet(packet)
    }

    /// Запись `encoder_output` за пакет `raw_pts_us`, как её отдаёт слив Kotlin для `.mov` (запись нашим муксером —
    /// всегда отдельным потоком, `decoupled`). Момент выдачи настоящий (BOOTTIME). У подставного кодера нет выходного
    /// буфера, который освобождают, и нет очереди слива, поэтому `release_ns` — ноль, а ожидания пакета и места в
    /// очереди записи в запись не входят (они необязательные).
    fn journal_encoder_output(&self, raw_pts_us: i64) {
        let Some(journal) = &self.drain_journal else {
            return;
        };
        let handed_over_at = Instant::now();
        let dequeued_ns = i64::try_from(boottime_ns()).unwrap_or(i64::MAX);
        journal.emit_speed_encoder(|| {
            SpeedEncoderRecord::EncoderOutput(EncoderOutputRecord {
                backend: MuxerBackend::RustMov,
                write_mode: EncoderWriteMode::Decoupled,
                raw_pts_us,
                dequeued_ns,
                dequeue_wait_ns: None,
                drain: Some(EncoderDrainTimings {
                    busy_ns: u64::try_from(handed_over_at.elapsed().as_nanos()).unwrap_or(u64::MAX),
                    release_ns: 0,
                }),
                handoff_wait_ns: None,
                queue_depth: None,
            })
        });
    }

    /// Следующий пакет: конфигурация, затем пакет по очередному показу; `None` — новых показов нет.
    fn next_packet(&self) -> Option<VideoEncodedPacket> {
        let mut emission = self.emission.lock().unwrap_or_else(PoisonError::into_inner);
        if !emission.parameter_sets_sent {
            emission.parameter_sets_sent = true;
            return Some(VideoEncodedPacket {
                is_config: true,
                is_keyframe: false,
                pts_us: 0,
                payload: self.clip.parameter_sets.clone(),
            });
        }
        let presented = self.presented_log.lock().unwrap_or_else(PoisonError::into_inner);
        let &(_present_id, pts_ns) = presented.presented.get(emission.packets_emitted)?;
        let frame = self.clip.frame_for_packet(emission.packets_emitted);
        emission.packets_emitted += 1;
        Some(VideoEncodedPacket {
            is_config: false,
            is_keyframe: frame.is_key_frame,
            pts_us: pts_ns / NANOS_PER_MICRO,
            payload: frame.annex_b.clone(),
        })
    }
}

impl VideoRecorderSession for PacketsFromEncoderLog {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        // Вход кодера в стенде — подставной приёмник рендера, настоящей `Surface` нет.
        None
    }

    fn set_paused(&mut self, _update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        VideoRecorderRuntimeState::Running
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        // Rust-муксер завершает файл сам (`publish_mov_draft`), системный путь не используется.
        Err(VideoRecorderFailure::Platform {
            reason: "стенд не использует системный муксер".to_owned(),
        })
    }

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.output_file.take()
    }

    fn poll_video_packet(&self, _timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        if let Some(packet) = self.next_packet() {
            return Ok(self.hand_over(packet));
        }
        // Конец потока — только когда остановку подтвердили И показов больше нет (последний показ уже выдан).
        if self.end_of_stream_signaled.load(Ordering::Acquire) {
            return Ok(match self.next_packet() {
                Some(packet) => self.hand_over(packet),
                None => VideoPacketPoll::EndOfStream,
            });
        }
        std::thread::sleep(IDLE_POLL_SLEEP);
        Ok(VideoPacketPoll::Empty)
    }

    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.end_of_stream_signaled.store(true, Ordering::Release);
        Ok(())
    }

    fn publish_mov_draft(&mut self, _final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        Ok(Some(format!("file://{}", self.output_path.display())))
    }

    fn abort(self: Box<Self>) {}
}
