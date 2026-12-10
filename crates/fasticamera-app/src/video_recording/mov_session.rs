//! Активная сессия чистого Rust ISOBMFF/QuickTime-муксера (`QuickTimeMovMuxer`):
//! * `.mov` с несжатым `WAV/LPCM` (`16/24-bit`);
//! * `.mp4` с `AAC-LC` (`mp4a` + `esds` + `edts/elst`, решение `VD22`).
//!
//! Оба пути пишут напрямую через буферизованный [`SeekableFdWriter`] поверх файлового
//! дескриптора (в т.ч. `SAF ParcelFileDescriptor` USB OTG) без временных копий во внутренней памяти.

use std::collections::VecDeque;
use std::io::{Seek, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use shell_contract::surface::NativeSurface;
use shell_contract::video_recorder::{
    AudioPacketPoll, VideoOutputTarget, VideoPacketPoll, VideoRecorderFailure, VideoRecorderRuntimeState,
    VideoRecorderSession,
};
use video_contract::{ContainerFormat, PcmBitDepth, SegmentPolicy, VideoCodec, VideoColorProfile};
use video_output::{
    ActiveVideoEncoder, EncoderFinishStats, EncoderHealth, EncoderPauseState, MovAudioTrackConfig, MovMuxerConfig,
    MovMuxerError, MovVideoTrackConfig, QuickTimeMovMuxer, SeekableFdWriter, StorageIoFailureKind, VideoContainerSink,
    VideoEncoderPortError, VideoSampleClock, build_aac_lc_audio_specific_config, classify_io_error,
};

use super::audio_pipeline::{AudioPipelineHandle, AudioPipelineSummary, MovAudioChunk};

const FDK_AAC_PRIMING_SAMPLES: u32 = 1600;

/// Конфигурация аудиодорожки в [`MovActiveEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustMuxAudioKind {
    /// Без аудио.
    None,
    /// Несжатый LPCM в `.mov`.
    MovLpcm { bit_depth: PcmBitDepth },
    /// Сжатый AAC-LC (`mp4a` + `esds` + `edts/elst`) в `.mp4` (решение `VD22`).
    Mp4AacLc { bitrate_bps: u32, priming_samples: u32 },
}

/// Параметры открытия сессии чистого Rust-муксера (`.mov` LPCM или `.mp4` AAC-LC).
pub struct MovSessionParams {
    pub container: ContainerFormat,
    pub target: VideoOutputTarget,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub orientation_hint_degrees: u16,
    pub color: VideoColorProfile,
    pub hdr_peak_nits: u16,
    pub sample_rate_hz: u32,
    pub channel_count: u8,
    pub audio_kind: RustMuxAudioKind,
}

#[derive(Debug)]
struct MovMuxOutcome {
    result: Result<EncoderFinishStats, VideoEncoderPortError>,
}

/// Адаптер [`ActiveVideoEncoder`], собирающий `.mov` или `.mp4` через [`QuickTimeMovMuxer`]
/// в отдельном рабочем потоке `fasticamera-video-mux`.
pub struct MovActiveEncoder {
    input_surface: Option<NativeSurface>,
    audio: Option<AudioPipelineHandle>,
    shared_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    stop_requested: Arc<AtomicBool>,
    abort_requested: Arc<AtomicBool>,
    timeout_ms: Arc<Mutex<Duration>>,
    health: Arc<Mutex<EncoderHealth>>,
    bytes_written: Arc<AtomicU64>,
    worker: Option<JoinHandle<MovMuxOutcome>>,
}

impl MovActiveEncoder {
    /// Забирает FD и потоки пакетов у платформенной сессии и запускает поток Rust-муксера поверх `File`.
    pub fn start(
        mut session: Box<dyn VideoRecorderSession>,
        params: MovSessionParams,
        audio: Option<(AudioPipelineHandle, Option<Receiver<MovAudioChunk>>)>,
        shared_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    ) -> Result<Self, VideoEncoderPortError> {
        let output_file = match session.take_mov_output_file() {
            Some(file) => file,
            None => {
                session.abort();
                return Err(VideoEncoderPortError::StartFailed {
                    reason: "платформенная сессия Rust-муксера не отдала выходной файловый дескриптор".to_owned(),
                });
            }
        };
        Self::start_with_writer(
            session,
            SeekableFdWriter::new(output_file),
            params,
            audio,
            shared_audio_summary,
        )
    }

    /// Обобщённый запуск поверх любого `Write + Seek + Send` (используется и в тестах обрыва USB `EIO`/`ENODEV`).
    pub fn start_with_writer<W: Write + Seek + Send + 'static>(
        mut session: Box<dyn VideoRecorderSession>,
        writer: SeekableFdWriter<W>,
        params: MovSessionParams,
        audio: Option<(AudioPipelineHandle, Option<Receiver<MovAudioChunk>>)>,
        shared_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    ) -> Result<Self, VideoEncoderPortError> {
        let input_surface = session.take_input_surface();
        let bytes_written = writer.bytes_written_handle();
        let writer_failure_code = writer.failure_code_handle();

        let audio_cfg = match params.audio_kind {
            RustMuxAudioKind::None => None,
            RustMuxAudioKind::MovLpcm { bit_depth } => Some(MovAudioTrackConfig::lpcm(
                params.sample_rate_hz,
                params.channel_count,
                bit_depth,
            )),
            RustMuxAudioKind::Mp4AacLc {
                bitrate_bps,
                priming_samples,
            } => Some(MovAudioTrackConfig::aac_lc(
                params.sample_rate_hz,
                params.channel_count,
                bitrate_bps,
                priming_samples,
            )),
        };

        let mut muxer = match QuickTimeMovMuxer::create(
            writer,
            MovMuxerConfig {
                container: params.container,
                video: MovVideoTrackConfig {
                    codec: params.codec,
                    width: params.width,
                    height: params.height,
                    fps: params.fps,
                    orientation_hint_degrees: params.orientation_hint_degrees,
                    color: params.color,
                    hdr_peak_nits: params.hdr_peak_nits,
                },
                audio: audio_cfg,
                segment_policy: SegmentPolicy::SingleFile,
            },
        ) {
            Ok(muxer) => muxer,
            Err(err) => {
                session.abort();
                return Err(map_mux_start_error(&err));
            }
        };

        // Запасной AudioSpecificConfig на случай если MediaCodec отдаст пакет до INFO_OUTPUT_FORMAT_CHANGED.
        if let RustMuxAudioKind::Mp4AacLc { .. } = params.audio_kind
            && let Ok(asc) = build_aac_lc_audio_specific_config(params.sample_rate_hz, params.channel_count)
        {
            muxer.set_audio_codec_config(&asc);
        }

        let (audio_handle, audio_rx) = match audio {
            Some((h, Some(rx))) => (Some(h), rx),
            Some((h, None)) => {
                let (_tx, rx) = mpsc::sync_channel(1);
                (Some(h), rx)
            }
            None => {
                let (_tx, rx) = mpsc::sync_channel(1);
                (None, rx)
            }
        };

        let stop_requested = Arc::new(AtomicBool::new(false));
        let abort_requested = Arc::new(AtomicBool::new(false));
        let timeout_ms = Arc::new(Mutex::new(Duration::from_secs(10)));
        let health = Arc::new(Mutex::new(EncoderHealth::Running));

        let stop_w = Arc::clone(&stop_requested);
        let abort_w = Arc::clone(&abort_requested);
        let timeout_w = Arc::clone(&timeout_ms);
        let health_w = Arc::clone(&health);
        let has_audio_pipeline = audio_handle.is_some();

        let worker = thread::Builder::new()
            .name("fasticamera-video-mux".to_owned())
            .spawn(move || {
                run_mux_worker(
                    session,
                    muxer,
                    audio_rx,
                    has_audio_pipeline,
                    params,
                    stop_w,
                    abort_w,
                    timeout_w,
                    health_w,
                    writer_failure_code,
                )
            })
            .map_err(|err| VideoEncoderPortError::StartFailed {
                reason: format!("не удалось запустить поток Rust-муксера: {err}"),
            })?;

        Ok(Self {
            input_surface,
            audio: audio_handle,
            shared_audio_summary,
            stop_requested,
            abort_requested,
            timeout_ms,
            health,
            bytes_written,
            worker: Some(worker),
        })
    }
}

impl ActiveVideoEncoder for MovActiveEncoder {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.input_surface.take()
    }

    fn set_paused(&mut self, state: EncoderPauseState) {
        if let Some(audio) = &self.audio {
            match state {
                EncoderPauseState::Paused => audio.set_paused(true, 0),
                EncoderPauseState::Recording { total_paused_offset_ns } => {
                    audio.set_paused(false, total_paused_offset_ns);
                }
            }
        }
    }

    fn poll_health(&self) -> EncoderHealth {
        if let Some(err) = self.audio.as_ref().and_then(AudioPipelineHandle::poll_error) {
            return EncoderHealth::Failed { detail: err };
        }
        self.health.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Acquire)
    }

    fn finish(mut self: Box<Self>, timeout: Duration) -> Result<EncoderFinishStats, VideoEncoderPortError> {
        if let Some(audio) = self.audio.take() {
            let summary = audio.stop_and_join();
            *self.shared_audio_summary.lock().unwrap_or_else(PoisonError::into_inner) = Some(summary);
        }
        *self.timeout_ms.lock().unwrap_or_else(PoisonError::into_inner) = timeout;
        self.stop_requested.store(true, Ordering::Release);

        let Some(worker) = self.worker.take() else {
            return Err(VideoEncoderPortError::FinalizeFailed {
                reason: "поток Rust-муксера уже завершился".to_owned(),
            });
        };
        match worker.join() {
            Ok(outcome) => outcome.result,
            Err(_) => Err(VideoEncoderPortError::FinalizeFailed {
                reason: "паника в потоке Rust-муксера".to_owned(),
            }),
        }
    }

    fn abort(mut self: Box<Self>) {
        if let Some(audio) = self.audio.take() {
            let summary = audio.stop_and_join();
            *self.shared_audio_summary.lock().unwrap_or_else(PoisonError::into_inner) = Some(summary);
        }
        self.abort_requested.store(true, Ordering::Release);
        self.stop_requested.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

enum MuxLoopFailure {
    UsbDisconnected(String),
    Other(String),
}

impl MuxLoopFailure {
    fn from_mux_error(err: &MovMuxerError, failure_code: u8) -> Self {
        if failure_code == 1 {
            return Self::UsbDisconnected(err.to_string());
        }
        if let MovMuxerError::Io(io_err) = err
            && classify_io_error(io_err) == StorageIoFailureKind::Disconnected
        {
            return Self::UsbDisconnected(io_err.to_string());
        }
        Self::Other(err.to_string())
    }
}

#[derive(Debug, Clone)]
struct PendingAacPacket {
    pts_us: i64,
    sample_count: u32,
    payload: Vec<u8>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "рабочий цикл муксера принимает все каналы и состояние одной пачкой"
)]
fn run_mux_worker<W: Write + Seek + Send>(
    mut session: Box<dyn VideoRecorderSession>,
    mut muxer: QuickTimeMovMuxer<SeekableFdWriter<W>>,
    audio_rx: Receiver<MovAudioChunk>,
    has_audio_pipeline: bool,
    params: MovSessionParams,
    stop_requested: Arc<AtomicBool>,
    abort_requested: Arc<AtomicBool>,
    timeout_ms: Arc<Mutex<Duration>>,
    health: Arc<Mutex<EncoderHealth>>,
    writer_failure_code: Arc<std::sync::atomic::AtomicU8>,
) -> MovMuxOutcome {
    let mut origin_boottime_us: Option<i64> = None;
    // Метки видеосэмплов файла: строгий рост со счётчиком вынужденных сдвигов (раньше сдвиг был молчаливым).
    let mut video_clock = VideoSampleClock::new();
    let mut last_audio_rel_pts_us: Option<i64> = None;
    let mut pending_lpcm: VecDeque<MovAudioChunk> = VecDeque::with_capacity(64);
    let mut pending_aac: VecDeque<PendingAacPacket> = VecDeque::with_capacity(64);
    let mut eos_sent = false;
    let mut eos_deadline: Option<Instant> = None;
    let mut video_eos_reached = false;
    let mut lpcm_disconnected = !has_audio_pipeline || !matches!(params.audio_kind, RustMuxAudioKind::MovLpcm { .. });
    let mut aac_eos_reached = !has_audio_pipeline || !matches!(params.audio_kind, RustMuxAudioKind::Mp4AacLc { .. });
    let mut mux_failure: Option<MuxLoopFailure> = None;

    let bytes_per_lpcm_frame = match params.audio_kind {
        RustMuxAudioKind::MovLpcm { bit_depth } => {
            usize::from(params.channel_count.max(1)) * usize::from(bit_depth.bits() / 8)
        }
        _ => 0,
    };
    let aac_priming_us = match params.audio_kind {
        RustMuxAudioKind::Mp4AacLc { priming_samples, .. } => {
            (i64::from(priming_samples) * 1_000_000) / i64::from(params.sample_rate_hz.max(1))
        }
        _ => (i64::from(FDK_AAC_PRIMING_SAMPLES) * 1_000_000) / i64::from(params.sample_rate_hz.max(1)),
    };

    while !abort_requested.load(Ordering::Acquire) {
        if stop_requested.load(Ordering::Acquire) && !eos_sent {
            eos_sent = true;
            let limit = *timeout_ms.lock().unwrap_or_else(PoisonError::into_inner);
            eos_deadline = Some(Instant::now() + limit);
            if let Err(err) = session.signal_video_end_of_stream() {
                mux_failure = Some(failure_from_recorder(&err));
                break;
            }
        }
        if let Some(deadline) = eos_deadline
            && Instant::now() >= deadline
        {
            break;
        }

        if let VideoRecorderRuntimeState::Failed(err) = session.poll_state() {
            mux_failure = Some(failure_from_recorder(&err));
            break;
        }

        // 1a) Ветка .mov: вычитываем обработанные LPCM-чанки из канала audio-engine.
        if !lpcm_disconnected {
            loop {
                match audio_rx.try_recv() {
                    Ok(chunk) => {
                        if let Some(origin) = origin_boottime_us {
                            if let Err(err) = write_aligned_lpcm(
                                &mut muxer,
                                &chunk,
                                origin,
                                params.sample_rate_hz,
                                bytes_per_lpcm_frame,
                                &mut last_audio_rel_pts_us,
                                writer_failure_code.load(Ordering::Acquire),
                            ) {
                                mux_failure = Some(err);
                                break;
                            }
                        } else {
                            if pending_lpcm.len() > 256 {
                                pending_lpcm.pop_front();
                            }
                            pending_lpcm.push_back(chunk);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        lpcm_disconnected = true;
                        break;
                    }
                }
            }
            if mux_failure.is_some() {
                break;
            }
        }

        // 1b) Ветка .mp4 (VD22 RustIsomMuxer): опрашиваем сжатые AAC-LC пакеты и csd-0 у MediaCodec.
        if !aac_eos_reached {
            loop {
                match session.poll_audio_packet(Duration::from_millis(0)) {
                    Ok(AudioPacketPoll::Packet(pkt)) => {
                        if pkt.is_config {
                            muxer.set_audio_codec_config(&pkt.payload);
                            continue;
                        }
                        let compensated_pts = pkt.pts_us - aac_priming_us;
                        if let Some(origin) = origin_boottime_us {
                            if let Err(err) = write_aligned_aac(
                                &mut muxer,
                                compensated_pts,
                                pkt.sample_count,
                                &pkt.payload,
                                origin,
                                &mut last_audio_rel_pts_us,
                                writer_failure_code.load(Ordering::Acquire),
                            ) {
                                mux_failure = Some(err);
                                break;
                            }
                        } else {
                            if pending_aac.len() > 256 {
                                pending_aac.pop_front();
                            }
                            pending_aac.push_back(PendingAacPacket {
                                pts_us: compensated_pts,
                                sample_count: pkt.sample_count,
                                payload: pkt.payload,
                            });
                        }
                    }
                    Ok(AudioPacketPoll::Empty) => break,
                    Ok(AudioPacketPoll::EndOfStream) => {
                        aac_eos_reached = true;
                        break;
                    }
                    Err(err) => {
                        mux_failure = Some(failure_from_recorder(&err));
                        break;
                    }
                }
            }
            if mux_failure.is_some() {
                break;
            }
        }

        // 2) Опрашиваем видеопакет от аппаратного видеокодера.
        if !video_eos_reached {
            match session.poll_video_packet(Duration::from_millis(4)) {
                Ok(VideoPacketPoll::Packet(pkt)) => {
                    if pkt.is_config {
                        muxer.set_video_codec_config(&pkt.payload);
                        continue;
                    }
                    let origin = match origin_boottime_us {
                        Some(o) => o,
                        None => {
                            origin_boottime_us = Some(pkt.pts_us);
                            while let Some(chunk) = pending_lpcm.pop_front() {
                                if let Err(err) = write_aligned_lpcm(
                                    &mut muxer,
                                    &chunk,
                                    pkt.pts_us,
                                    params.sample_rate_hz,
                                    bytes_per_lpcm_frame,
                                    &mut last_audio_rel_pts_us,
                                    writer_failure_code.load(Ordering::Acquire),
                                ) {
                                    mux_failure = Some(err);
                                    break;
                                }
                            }
                            while mux_failure.is_none()
                                && let Some(apkt) = pending_aac.pop_front()
                            {
                                if let Err(err) = write_aligned_aac(
                                    &mut muxer,
                                    apkt.pts_us,
                                    apkt.sample_count,
                                    &apkt.payload,
                                    pkt.pts_us,
                                    &mut last_audio_rel_pts_us,
                                    writer_failure_code.load(Ordering::Acquire),
                                ) {
                                    mux_failure = Some(err);
                                    break;
                                }
                            }
                            pkt.pts_us
                        }
                    };
                    if mux_failure.is_some() {
                        break;
                    }
                    let rel_pts_us = video_clock.file_pts_us(pkt.pts_us);
                    debug_assert_eq!(
                        video_clock.origin_us(),
                        Some(origin),
                        "ноль файла видео = ноль выравнивания звука"
                    );
                    if let Err(err) = muxer.write_video_frame(rel_pts_us, pkt.is_keyframe, &pkt.payload) {
                        mux_failure = Some(MuxLoopFailure::from_mux_error(
                            &err,
                            writer_failure_code.load(Ordering::Acquire),
                        ));
                        break;
                    }
                }
                Ok(VideoPacketPoll::Empty) => {}
                Ok(VideoPacketPoll::EndOfStream) => {
                    video_eos_reached = true;
                    if aac_eos_reached && lpcm_disconnected {
                        break;
                    }
                }
                Err(err) => {
                    mux_failure = Some(failure_from_recorder(&err));
                    break;
                }
            }
        } else if eos_sent && lpcm_disconnected && aac_eos_reached {
            break;
        }
    }

    if abort_requested.load(Ordering::Acquire) || mux_failure.is_some() {
        let port_err = match mux_failure {
            Some(MuxLoopFailure::UsbDisconnected(reason)) => {
                *health.lock().unwrap_or_else(PoisonError::into_inner) = EncoderHealth::UsbDisconnected;
                let _ = reason;
                VideoEncoderPortError::UsbDisconnected
            }
            Some(MuxLoopFailure::Other(reason)) => {
                *health.lock().unwrap_or_else(PoisonError::into_inner) =
                    EncoderHealth::Failed { detail: reason.clone() };
                VideoEncoderPortError::FinalizeFailed { reason }
            }
            None => VideoEncoderPortError::FinalizeFailed {
                reason: "запись Rust-муксера прервана".to_owned(),
            },
        };
        muxer.abort();
        drop(muxer);
        session.abort();
        return MovMuxOutcome { result: Err(port_err) };
    }

    if let Some(origin) = origin_boottime_us
        && !lpcm_disconnected
    {
        while let Ok(chunk) = audio_rx.try_recv() {
            if let Err(err) = write_aligned_lpcm(
                &mut muxer,
                &chunk,
                origin,
                params.sample_rate_hz,
                bytes_per_lpcm_frame,
                &mut last_audio_rel_pts_us,
                writer_failure_code.load(Ordering::Acquire),
            ) {
                *health.lock().unwrap_or_else(PoisonError::into_inner) = match &err {
                    MuxLoopFailure::UsbDisconnected(_) => EncoderHealth::UsbDisconnected,
                    MuxLoopFailure::Other(msg) => EncoderHealth::Failed { detail: msg.clone() },
                };
                muxer.abort();
                drop(muxer);
                session.abort();
                return MovMuxOutcome {
                    result: Err(match err {
                        MuxLoopFailure::UsbDisconnected(_) => VideoEncoderPortError::UsbDisconnected,
                        MuxLoopFailure::Other(reason) => VideoEncoderPortError::FinalizeFailed { reason },
                    }),
                };
            }
        }
    }

    let video_frames = muxer.video_frames_written();
    if video_clock.forced_steps() > 0 {
        // Кодер выдал метки, не выросшие после усечения до мкс: это дефект кормления, а не норма — не молчим.
        tracing::warn!(
            forced_steps = video_clock.forced_steps(),
            video_frames,
            "метки видеосэмплов пришлось сдвигать ради строгого роста"
        );
    }
    let audio_frames = muxer.audio_frames_written();
    let final_size = match muxer.finish() {
        Ok(size) => size,
        Err(err) => {
            let loop_err = MuxLoopFailure::from_mux_error(&err, writer_failure_code.load(Ordering::Acquire));
            muxer.abort();
            drop(muxer);
            session.abort();
            return MovMuxOutcome {
                result: Err(match loop_err {
                    MuxLoopFailure::UsbDisconnected(_) => VideoEncoderPortError::UsbDisconnected,
                    MuxLoopFailure::Other(reason) => VideoEncoderPortError::FinalizeFailed { reason },
                }),
            };
        }
    };
    // Важно: явно закрываем `SeekableFdWriter` / FD ДО публикации черновика в MediaStore/SAF.
    drop(muxer);

    let media_uri = match session.publish_mov_draft(final_size) {
        Ok(uri) => uri,
        Err(err) => {
            return MovMuxOutcome {
                result: Err(match failure_from_recorder(&err) {
                    MuxLoopFailure::UsbDisconnected(_) => VideoEncoderPortError::UsbDisconnected,
                    MuxLoopFailure::Other(reason) => VideoEncoderPortError::FinalizeFailed { reason },
                }),
            };
        }
    };
    let file_path = match params.target {
        VideoOutputTarget::FilePath { path } => Some(path),
        VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => None,
    };

    MovMuxOutcome {
        result: Ok(EncoderFinishStats {
            media_uri,
            file_path,
            file_size_bytes: final_size,
            encoded_video_frames: video_frames,
            encoded_audio_frames: audio_frames,
            container_finalized: video_eos_reached && final_size > 0,
            video_pts_forced_steps: video_clock.forced_steps(),
        }),
    }
}

fn failure_from_recorder(err: &VideoRecorderFailure) -> MuxLoopFailure {
    match err {
        VideoRecorderFailure::UsbDisconnected { reason } => MuxLoopFailure::UsbDisconnected(reason.clone()),
        other => MuxLoopFailure::Other(other.to_string()),
    }
}

fn map_mux_start_error(err: &MovMuxerError) -> VideoEncoderPortError {
    if let MovMuxerError::Io(io_err) = err
        && classify_io_error(io_err) == StorageIoFailureKind::Disconnected
    {
        return VideoEncoderPortError::UsbDisconnected;
    }
    VideoEncoderPortError::StartFailed {
        reason: err.to_string(),
    }
}

fn write_aligned_aac<W: Write + Seek + Send>(
    muxer: &mut QuickTimeMovMuxer<SeekableFdWriter<W>>,
    pts_us: i64,
    sample_count: u32,
    payload: &[u8],
    origin_boottime_us: i64,
    last_audio_rel_pts_us: &mut Option<i64>,
    writer_failure_code: u8,
) -> Result<(), MuxLoopFailure> {
    if payload.is_empty() || sample_count == 0 {
        return Ok(());
    }
    let mut rel_pts_us = pts_us - origin_boottime_us;
    if rel_pts_us < 0 {
        return Ok(());
    }
    if let Some(prev) = *last_audio_rel_pts_us
        && rel_pts_us <= prev
    {
        rel_pts_us = prev + 1;
    }
    muxer
        .write_audio_aac_packet(rel_pts_us, sample_count, payload)
        .map_err(|err| MuxLoopFailure::from_mux_error(&err, writer_failure_code))?;
    *last_audio_rel_pts_us = Some(rel_pts_us);
    Ok(())
}

/// Выравнивает LPCM-чанк на `origin_boottime_us` (обрезает сэмплы до первого кадра видео с точностью до 1 семпла).
fn write_aligned_lpcm<W: Write + Seek + Send>(
    muxer: &mut QuickTimeMovMuxer<SeekableFdWriter<W>>,
    chunk: &MovAudioChunk,
    origin_boottime_us: i64,
    sample_rate_hz: u32,
    bytes_per_frame: usize,
    last_audio_rel_pts_us: &mut Option<i64>,
    writer_failure_code: u8,
) -> Result<(), MuxLoopFailure> {
    if chunk.frames == 0 || chunk.pcm_bytes.is_empty() || bytes_per_frame == 0 {
        return Ok(());
    }
    let rel_start_us = chunk.pts_us - origin_boottime_us;
    let chunk_dur_us = (i64::from(chunk.frames) * 1_000_000) / i64::from(sample_rate_hz.max(1));
    if rel_start_us + chunk_dur_us <= 0 {
        return Ok(());
    }

    // Если самый первый аудиочанк начался позже первого видеокадра (`rel_start_us > 0`),
    // добавляем в начало LPCM-дорожки тишину от `pts_us = 0` до `rel_start_us`.
    if last_audio_rel_pts_us.is_none() && rel_start_us > 0 {
        let pad_frames = ((rel_start_us.min(2_000_000) * i64::from(sample_rate_hz)) / 1_000_000) as usize;
        if pad_frames > 0 {
            const PAD_BLOCK_FRAMES: usize = 4096;
            let zero_block = vec![0_u8; PAD_BLOCK_FRAMES * bytes_per_frame];
            let mut remaining = pad_frames;
            let mut next_pts_us = 0_i64;
            while remaining > 0 {
                let step = remaining.min(PAD_BLOCK_FRAMES);
                let byte_len = step * bytes_per_frame;
                muxer
                    .write_audio_pcm_chunk(next_pts_us, &zero_block[..byte_len])
                    .map_err(|err| MuxLoopFailure::from_mux_error(&err, writer_failure_code))?;
                *last_audio_rel_pts_us = Some(next_pts_us);
                let adv_us = ((step as i64) * 1_000_000) / i64::from(sample_rate_hz.max(1));
                next_pts_us = next_pts_us.saturating_add(adv_us.max(1));
                remaining -= step;
            }
        }
    }

    let (mut pts_us, slice) = if rel_start_us < 0 {
        let skip_frames_u64 = (((-rel_start_us) * i64::from(sample_rate_hz)) / 1_000_000) as usize;
        let skip_frames = skip_frames_u64.min(chunk.frames as usize);
        let skip_bytes = skip_frames * bytes_per_frame;
        if skip_bytes >= chunk.pcm_bytes.len() {
            return Ok(());
        }
        let adjusted_pts = (rel_start_us + ((skip_frames as i64 * 1_000_000) / i64::from(sample_rate_hz))).max(0);
        (adjusted_pts, &chunk.pcm_bytes[skip_bytes..])
    } else {
        (rel_start_us, chunk.pcm_bytes.as_slice())
    };

    if let Some(prev) = *last_audio_rel_pts_us
        && pts_us <= prev
    {
        pts_us = prev + 1;
    }
    muxer
        .write_audio_pcm_chunk(pts_us, slice)
        .map_err(|err| MuxLoopFailure::from_mux_error(&err, writer_failure_code))?;
    *last_audio_rel_pts_us = Some(pts_us);
    Ok(())
}
