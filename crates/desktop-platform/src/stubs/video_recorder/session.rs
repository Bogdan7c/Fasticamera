//! Сессия записи приёмника без кодека: то, что на телефоне делают `MediaCodec` и `MediaMuxer`.
//!
//! Приложение видит обычную сессию и идёт своими путями, оба без файла:
//! * системный `.mp4` — сессия сама отвечает на `finish` статистикой принятого;
//! * Rust-муксер (`.mov` и `.mp4` продукта) — муксеру отдаётся `/dev/null`, видеопакетов нет (сжимать нечем),
//!   конец потока приходит по команде остановки. Муксер закрывает пустой контейнер «в никуда», на диске ничего.

use std::fs::{File, OpenOptions};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use shell_contract::surface::{NativeSurface, SurfaceGeneration};
use shell_contract::turns::Wait;
use shell_contract::video_recorder::{
    AudioPcmQueue, RecordingOutput, VideoAudioTrackSpec, VideoPacketPoll, VideoPauseUpdate, VideoRecorderFailure,
    VideoRecorderRuntimeState, VideoRecorderSession, VideoRecorderStats,
};

use super::intake::{FrameIntake, IntakeSurface, RecordingState};
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Куда Rust-муксер пишет заголовки пустого контейнера: ядро всё выбрасывает, файла не появляется.
const MUXER_SINK_PATH: &str = "/dev/null";

/// Очередь PCM дорожки AAC: звук принят и посчитан, не кодируется.
struct PcmIntake {
    intake: Arc<FrameIntake>,
    channel_count: u16,
}

impl AudioPcmQueue for PcmIntake {
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        self.intake.accept_audio(pcm_i16_le.len(), self.channel_count, pts_us);
        Ok(())
    }

    fn signal_eos(&self) {}
}

pub(super) struct DesktopRecorderSession {
    intake: Arc<FrameIntake>,
    journal: RunJournal,
    surface_generation: SurfaceGeneration,
    surface_taken: bool,
    paused: bool,
    /// `Some` — путь Rust-муксера; отдаётся ему один раз.
    muxer_sink: Option<File>,
    /// `Some` — дорожка AAC: приложение само кладёт сюда обработанный PCM.
    pcm_queue: Option<Arc<PcmIntake>>,
    end_of_stream: AtomicBool,
}

impl DesktopRecorderSession {
    /// Готовит сессию под дорожку `audio`: путь Rust-муксера требует приёмника файла уже на открытии.
    pub(super) fn new(
        intake: Arc<FrameIntake>,
        journal: RunJournal,
        surface_generation: SurfaceGeneration,
        audio: VideoAudioTrackSpec,
    ) -> Result<Self, VideoRecorderFailure> {
        let muxer_sink = match audio {
            VideoAudioTrackSpec::ExternalMovLpcm { .. } | VideoAudioTrackSpec::ExternalRustMp4Aac { .. } => {
                let sink = OpenOptions::new().write(true).open(MUXER_SINK_PATH).map_err(|error| {
                    VideoRecorderFailure::EncoderStartFailed {
                        reason: format!("{MUXER_SINK_PATH} для муксера не открыт: {error}"),
                    }
                })?;
                Some(sink)
            }
            VideoAudioTrackSpec::Disabled
            | VideoAudioTrackSpec::Aac { .. }
            | VideoAudioTrackSpec::AacExternalPcm { .. } => None,
        };
        let pcm_queue = match audio {
            VideoAudioTrackSpec::AacExternalPcm { channel_count, .. }
            | VideoAudioTrackSpec::ExternalRustMp4Aac { channel_count, .. } => Some(Arc::new(PcmIntake {
                intake: Arc::clone(&intake),
                channel_count,
            })),
            VideoAudioTrackSpec::Disabled
            | VideoAudioTrackSpec::Aac { .. }
            | VideoAudioTrackSpec::ExternalMovLpcm { .. } => None,
        };
        Ok(Self {
            intake,
            journal,
            surface_generation,
            surface_taken: false,
            paused: false,
            muxer_sink,
            pcm_queue,
            end_of_stream: AtomicBool::new(false),
        })
    }

    /// Закрывает накопитель и пишет итог в журнал прогона — один раз, каким бы путём сессия ни кончилась.
    fn close(&self, outcome: RecordingState) {
        let Some(report) = self.intake.close(outcome) else {
            return;
        };
        let (call, journaled) = if outcome == RecordingState::Finished {
            ("finish", StubOutcome::Done)
        } else {
            ("abort", StubOutcome::Failed)
        };
        self.journal
            .record(StubService::VideoRecorder, call, &report.summary(), journaled);
    }
}

impl VideoRecorderSession for DesktopRecorderSession {
    fn output(&self) -> RecordingOutput {
        RecordingOutput::NoFile
    }

    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            return None;
        }
        self.surface_taken = true;
        Some(NativeSurface::new(
            self.surface_generation,
            Box::new(IntakeSurface {
                intake: Arc::clone(&self.intake),
            }),
        ))
    }

    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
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
        if self.paused {
            VideoRecorderRuntimeState::Paused
        } else {
            VideoRecorderRuntimeState::Running
        }
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        // Ждать нечего: к остановке рендер уже отключил кодер, все показы сделаны.
        self.close(RecordingState::Finished);
        let report = self.intake.report();
        let raw_pts_us: Vec<i64> = report.frames.iter().map(|frame| frame.pts_ns / 1_000).collect();
        Ok(VideoRecorderStats {
            encoded_video_frames: report.frames.len() as u64,
            video_first_pts_us: raw_pts_us.first().copied(),
            video_last_pts_us: raw_pts_us.last().copied(),
            video_raw_pts_us: raw_pts_us,
            encoded_audio_frames: report.audio_sample_frames,
            audio_first_pts_us: report.audio_first_pts_us,
            audio_last_pts_us: report.audio_last_pts_us,
            reached_eos: true,
            // Файла нет: ни адреса, ни пути, ни байт (см. `output`).
            ..VideoRecorderStats::default()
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

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.muxer_sink.take()
    }

    fn poll_video_packet(&self, timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        if self.end_of_stream.load(Ordering::Acquire) {
            return Ok(VideoPacketPoll::EndOfStream);
        }
        // Пакетов не будет: выдерживаем срок опроса, чтобы поток муксера не крутился вхолостую.
        let waiting = Wait::begin_limited(timeout);
        while !waiting.expired() {
            waiting.pause(timeout);
        }
        Ok(VideoPacketPoll::Empty)
    }

    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        self.end_of_stream.store(true, Ordering::Release);
        Ok(())
    }

    fn publish_mov_draft(&mut self, _final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        self.close(RecordingState::Finished);
        Ok(None)
    }

    fn abort(self: Box<Self>) {
        self.close(RecordingState::Aborted);
    }
}

impl Drop for DesktopRecorderSession {
    fn drop(&mut self) {
        // Брошенная без остановки сессия не остаётся «идущей»; после `finish` это ничего не меняет.
        self.close(RecordingState::Aborted);
    }
}
