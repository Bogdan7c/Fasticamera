//! Сессия записи на ПК: то, что на телефоне делают `MediaCodec` и `ParcelFileDescriptor` черновика.
//!
//! Файл собирает Rust-муксер приложения: сессия даёт ему черновик ([`DraftFile`]) и пакеты кодеров, а после
//! `finish` муксера публикует черновик. Всё, что не кончилось публикацией (сбой, отмена, брошенная сессия), не
//! оставляет ни файла, ни процессов.

use std::ffi::c_void;
use std::fs::File;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use shell_contract::ready_frame::{ReadyFrame, ReadyFrameReceiver, ReadyFrameRequest};
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::video_recorder::{
    AudioPacketPoll, AudioPcmQueue, VideoOutputTarget, VideoPacketPoll, VideoPauseUpdate, VideoRecorderFailure,
    VideoRecorderRuntimeState, VideoRecorderSession, VideoRecorderStats,
};

use super::audio_stream::AudioStream;
use super::packet_journal::PacketJournal;
use super::report::{FrameDecision, Ledger, RecordingState};
use super::video_stream::{VideoStream, mid_stream};
use crate::draft_file::DraftFile;
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Что сессия делит с поверхностью кодера и очередью звука: их жизнь не привязана к жизни сессии.
pub(super) struct Intake {
    pub ledger: Arc<Ledger>,
    pub video: VideoStream,
    pub audio: Option<Arc<AudioStream>>,
    pub request: ReadyFrameRequest,
    pub width: u32,
    pub height: u32,
}

impl Intake {
    /// Кадр не той раскладки: рендер и кодер разошлись, файл из таких кадров был бы мусором.
    fn mismatch(&self, frame: &ReadyFrame) -> Option<String> {
        let expected = self.request.pixels.frame_bytes(self.width, self.height);
        let fits = (frame.width, frame.height, frame.pixels) == (self.width, self.height, self.request.pixels)
            && Some(frame.memory.bytes().len()) == expected;
        (!fits).then(|| {
            format!(
                "рендер отдал кадр {}x{} {:?} из {} байт, ждали {}x{} {:?} из {} байт",
                frame.width,
                frame.height,
                frame.pixels,
                frame.memory.bytes().len(),
                self.width,
                self.height,
                self.request.pixels,
                expected.unwrap_or(0),
            )
        })
    }
}

impl ReadyFrameReceiver for Intake {
    fn request(&self) -> ReadyFrameRequest {
        self.request
    }

    fn accept(&self, frame: ReadyFrame) {
        if self.ledger.frame(frame.present_id, frame.pts_ns) == FrameDecision::Drop {
            return;
        }
        if let Some(reason) = self.mismatch(&frame) {
            tracing::error!(target: "desktop_platform::recorder", reason, "кадр записи отвергнут");
            self.video.fail(reason);
            return;
        }
        if let Some(audio) = &self.audio {
            audio.start_at(frame.pts_ns / 1_000);
        }
        self.video.submit(frame);
    }
}

/// Поверхность кодера без окна: рендер отдаёт ей готовые кадры байтами.
struct EncoderSurface {
    intake: Arc<Intake>,
}

impl PlatformWindow for EncoderSurface {
    fn raw_window(&self) -> NonNull<c_void> {
        // ПК-бэкенд строит цель кодера сам и указатель не разыменовывает.
        NonNull::dangling()
    }

    fn ready_frame_receiver(&self) -> Option<Arc<dyn ReadyFrameReceiver>> {
        Some(Arc::clone(&self.intake) as Arc<dyn ReadyFrameReceiver>)
    }
}

/// Очередь PCM дорожки AAC.
struct PcmIntake {
    ledger: Arc<Ledger>,
    audio: Arc<AudioStream>,
    channel_count: u16,
}

impl AudioPcmQueue for PcmIntake {
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        self.ledger.audio(pcm_i16_le.len(), self.channel_count, pts_us);
        if let Some(reason) = self.audio.failure() {
            return Err(mid_stream(reason));
        }
        self.audio.push_pcm(pcm_i16_le, pts_us);
        Ok(())
    }

    fn signal_eos(&self) {
        self.audio.end_audio();
    }
}

/// Черновик, в который пишет муксер.
pub(super) struct Output {
    pub draft: DraftFile,
    pub file: File,
}

/// Куда вернуть адрес после публикации.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PublishedAddress {
    /// Цель «медиатека»: приложение получает `file://`-адрес.
    Uri,
    /// Цель «прямой путь»: приложение знает путь само.
    None,
}

impl PublishedAddress {
    pub(super) fn of(target: &VideoOutputTarget) -> Self {
        match target {
            VideoOutputTarget::FilePath { .. } => Self::None,
            VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => Self::Uri,
        }
    }
}

pub(super) struct SessionParts {
    pub intake: Arc<Intake>,
    pub output: Output,
    pub address: PublishedAddress,
    pub surface_generation: SurfaceGeneration,
    pub audio_channel_count: u16,
    pub aac_priming_samples: u32,
    pub journal: RunJournal,
    pub packets: Option<PacketJournal>,
}

pub(super) struct DesktopRecorderSession {
    intake: Arc<Intake>,
    journal: RunJournal,
    surface_generation: SurfaceGeneration,
    surface_taken: bool,
    paused: bool,
    address: PublishedAddress,
    /// `None` — опубликован или удалён.
    draft: Option<DraftFile>,
    /// Отдаётся муксеру один раз.
    file: Option<File>,
    pcm_queue: Option<Arc<PcmIntake>>,
    aac_priming_samples: u32,
    packets: Mutex<Option<PacketJournal>>,
}

impl DesktopRecorderSession {
    pub(super) fn new(parts: SessionParts) -> Self {
        let pcm_queue = parts.intake.audio.as_ref().map(|audio| {
            Arc::new(PcmIntake {
                ledger: Arc::clone(&parts.intake.ledger),
                audio: Arc::clone(audio),
                channel_count: parts.audio_channel_count,
            })
        });
        Self {
            intake: parts.intake,
            journal: parts.journal,
            surface_generation: parts.surface_generation,
            surface_taken: false,
            paused: false,
            address: parts.address,
            draft: Some(parts.output.draft),
            file: Some(parts.output.file),
            pcm_queue,
            aac_priming_samples: parts.aac_priming_samples,
            packets: Mutex::new(parts.packets),
        }
    }

    fn failure(&self) -> Option<String> {
        self.intake
            .video
            .failure()
            .or_else(|| self.intake.audio.as_ref().and_then(|audio| audio.failure()))
    }

    /// Закрывает учёт и пишет итог в журнал прогона — один раз, каким бы путём сессия ни кончилась.
    fn close(&self, outcome: RecordingState, note: &str) {
        let Some(report) = self.intake.ledger.close(outcome) else {
            return;
        };
        let (call, journaled) = if outcome == RecordingState::Finished {
            ("finish", StubOutcome::Done)
        } else {
            ("abort", StubOutcome::Failed)
        };
        let mut detail = report.summary();
        if !note.is_empty() {
            detail = format!("{detail}; {note}");
        }
        self.journal
            .record(StubService::VideoRecorder, call, &detail, journaled);
    }

    /// Бросает запись: ни файла, ни процессов.
    fn discard(&mut self) {
        if let Some(draft) = self.draft.take() {
            // Причина сбоя кодера (если был) идёт в журнал вместе с итогом.
            let note = self.failure().unwrap_or_default();
            self.close(RecordingState::Aborted, &note);
            draft.discard();
        }
        self.intake.video.fail("запись брошена".to_owned());
        if let Some(audio) = &self.intake.audio {
            audio.close_input();
        }
    }

    /// Проверяет, что черновик — целый файл, и публикует его.
    fn publish(&self, draft: DraftFile, final_size_bytes: u64) -> Result<PathBuf, String> {
        self.intake.video.drained()?;
        if let Some(audio) = &self.intake.audio {
            audio.drained()?;
        }
        let on_disk = std::fs::metadata(draft.draft_path())
            .map_err(|error| format!("черновик {} не читается: {error}", draft.draft_path().display()))?
            .len();
        if on_disk != final_size_bytes {
            return Err(format!("в черновике {on_disk} байт, муксер написал {final_size_bytes}"));
        }
        draft.publish().map_err(|error| error.to_string())
    }
}

impl VideoRecorderSession for DesktopRecorderSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            return None;
        }
        self.surface_taken = true;
        Some(NativeSurface::new(
            self.surface_generation,
            Box::new(EncoderSurface {
                intake: Arc::clone(&self.intake),
            }),
        ))
    }

    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        // Кодеру делать нечего: на паузе рендер кадров не шлёт, а метки уже без паузы.
        let (call, detail) = match update {
            VideoPauseUpdate::Paused => ("pause", String::new()),
            VideoPauseUpdate::Resumed { total_paused_offset_us } => {
                ("resume", format!("всего на паузах {total_paused_offset_us} мкс"))
            }
        };
        self.paused = update == VideoPauseUpdate::Paused;
        self.journal
            .record(StubService::VideoRecorder, call, &detail, StubOutcome::Accepted);
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        match self.failure() {
            Some(reason) => VideoRecorderRuntimeState::Failed(mid_stream(reason)),
            None if self.paused => VideoRecorderRuntimeState::Paused,
            None => VideoRecorderRuntimeState::Running,
        }
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        // Так кончают системный муксер, которого на ПК нет: открытие такие дорожки отвергает.
        Err(VideoRecorderFailure::MuxerFailed {
            reason: "системного муксера на ПК нет: файл собирает муксер приложения".to_owned(),
        })
    }

    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        self.pcm_queue
            .as_ref()
            .map(|queue| Arc::clone(queue) as Arc<dyn AudioPcmQueue>)
    }

    fn queue_audio_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        match &self.pcm_queue {
            Some(queue) => queue.queue_pcm(pcm_i16_le, pts_us),
            None => Err(VideoRecorderFailure::Platform {
                reason: "у этой сессии нет дорожки внешнего PCM".to_owned(),
            }),
        }
    }

    fn signal_audio_eos(&self) {
        if let Some(audio) = &self.intake.audio {
            audio.end_audio();
        }
    }

    fn aac_priming_samples(&self) -> u32 {
        self.aac_priming_samples
    }

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.file.take()
    }

    fn poll_video_packet(&self, timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        let polled = self.intake.video.poll(timeout)?;
        if let VideoPacketPoll::Packet(packet) = &polled
            && !packet.is_config
            && let Some(journal) = self.journal_of_packets().as_mut()
        {
            journal.handed_over(packet.pts_us);
        }
        Ok(polled)
    }

    fn poll_audio_packet(&self, timeout: Duration) -> Result<AudioPacketPoll, VideoRecorderFailure> {
        match &self.intake.audio {
            Some(audio) => audio.poll(timeout),
            None => Ok(AudioPacketPoll::EndOfStream),
        }
    }

    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.intake.video.close_input();
        if let Some(audio) = &self.intake.audio {
            audio.close_input();
        }
        Ok(())
    }

    fn publish_mov_draft(&mut self, final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        let Some(draft) = self.draft.take() else {
            return Err(VideoRecorderFailure::MuxerFailed {
                reason: "черновик записи уже закрыт".to_owned(),
            });
        };
        match self.publish(draft, final_size_bytes) {
            Ok(path) => {
                let address = match self.address {
                    PublishedAddress::Uri => Some(crate::stubs::media_store::file_uri(&path)),
                    PublishedAddress::None => None,
                };
                self.intake.ledger.published(path);
                self.close(RecordingState::Finished, "");
                Ok(address)
            }
            Err(reason) => {
                self.close(RecordingState::Aborted, &reason);
                Err(VideoRecorderFailure::MuxerFailed { reason })
            }
        }
    }

    fn abort(mut self: Box<Self>) {
        self.discard();
    }
}

impl DesktopRecorderSession {
    fn journal_of_packets(&self) -> MutexGuard<'_, Option<PacketJournal>> {
        self.packets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for DesktopRecorderSession {
    fn drop(&mut self) {
        // Брошенная без остановки сессия не оставляет ни файла, ни процессов; после публикации это ничего не меняет.
        self.discard();
    }
}
