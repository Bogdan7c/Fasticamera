//! Активная сессия `.mov`: потоковый видеокодер + чистый Rust `QuickTimeMovMuxer` (`WAV/LPCM` 16/24-bit).

use std::collections::VecDeque;
use std::io::BufWriter;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use shell_contract::surface::NativeSurface;
use shell_contract::video_recorder::{
    VideoOutputTarget, VideoPacketPoll, VideoRecorderRuntimeState, VideoRecorderSession,
};
use video_contract::{ContainerFormat, PcmBitDepth, SegmentPolicy, VideoCodec, VideoColorProfile};
use video_output::{
    ActiveVideoEncoder, EncoderFinishStats, EncoderHealth, EncoderPauseState, MovAudioTrackConfig, MovMuxerConfig,
    MovVideoTrackConfig, QuickTimeMovMuxer, VideoContainerSink, VideoEncoderPortError,
};

use super::audio_pipeline::{AudioPipelineHandle, AudioPipelineSummary, MovAudioChunk};

/// Параметры открытия `.mov`-сессии с несжатым LPCM-звуком.
pub struct MovSessionParams {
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
    pub bit_depth: PcmBitDepth,
}

#[derive(Debug)]
struct MovMuxOutcome {
    result: Result<EncoderFinishStats, VideoEncoderPortError>,
}

/// Адаптер [`ActiveVideoEncoder`], собирающий `.mov` через [`QuickTimeMovMuxer`] в потоке `fasticamera-video-mux`.
pub struct MovActiveEncoder {
    input_surface: Option<NativeSurface>,
    audio: Option<AudioPipelineHandle>,
    shared_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    stop_requested: Arc<AtomicBool>,
    abort_requested: Arc<AtomicBool>,
    timeout_ms: Arc<Mutex<Duration>>,
    health: Arc<Mutex<Option<String>>>,
    worker: Option<JoinHandle<MovMuxOutcome>>,
}

impl MovActiveEncoder {
    /// Забирает FD и `VideoPacketPoll` у платформенной `MovVideoEncoderSession` и запускает муксер.
    pub fn start(
        mut session: Box<dyn VideoRecorderSession>,
        params: MovSessionParams,
        audio: Option<(AudioPipelineHandle, Receiver<MovAudioChunk>)>,
        shared_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    ) -> Result<Self, VideoEncoderPortError> {
        let input_surface = session.take_input_surface();
        let output_file = match session.take_mov_output_file() {
            Some(file) => file,
            None => {
                session.abort();
                return Err(VideoEncoderPortError::StartFailed {
                    reason: "платформенная .mov-сессия не отдала выходной файловый дескриптор".to_owned(),
                });
            }
        };

        let writer = BufWriter::with_capacity(256 * 1024, output_file);
        let audio_cfg = audio
            .as_ref()
            .map(|_| MovAudioTrackConfig::lpcm(params.sample_rate_hz, params.channel_count, params.bit_depth));
        let muxer = match QuickTimeMovMuxer::create(
            writer,
            MovMuxerConfig {
                container: ContainerFormat::Mov,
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
                return Err(VideoEncoderPortError::StartFailed {
                    reason: err.to_string(),
                });
            }
        };

        let (audio_handle, audio_rx) = match audio {
            Some((h, rx)) => (Some(h), rx),
            None => {
                let (_tx, rx) = mpsc::sync_channel(1);
                (None, rx)
            }
        };

        let stop_requested = Arc::new(AtomicBool::new(false));
        let abort_requested = Arc::new(AtomicBool::new(false));
        let timeout_ms = Arc::new(Mutex::new(Duration::from_secs(10)));
        let health = Arc::new(Mutex::new(None));

        let stop_w = Arc::clone(&stop_requested);
        let abort_w = Arc::clone(&abort_requested);
        let timeout_w = Arc::clone(&timeout_ms);
        let health_w = Arc::clone(&health);
        let has_audio = audio_handle.is_some();

        let worker = thread::Builder::new()
            .name("fasticamera-video-mux".to_owned())
            .spawn(move || {
                run_mov_mux_worker(
                    session, muxer, audio_rx, has_audio, params, stop_w, abort_w, timeout_w, health_w,
                )
            })
            .map_err(|err| VideoEncoderPortError::StartFailed {
                reason: format!("не удалось запустить поток муксера .mov: {err}"),
            })?;

        Ok(Self {
            input_surface,
            audio: audio_handle,
            shared_audio_summary,
            stop_requested,
            abort_requested,
            timeout_ms,
            health,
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
        if let Some(err) = self.health.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            return EncoderHealth::Failed { detail: err };
        }
        EncoderHealth::Running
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
                reason: "поток муксера .mov уже завершился".to_owned(),
            });
        };
        match worker.join() {
            Ok(outcome) => outcome.result,
            Err(_) => Err(VideoEncoderPortError::FinalizeFailed {
                reason: "паника в потоке муксера .mov".to_owned(),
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

#[allow(clippy::too_many_arguments)]
fn run_mov_mux_worker(
    mut session: Box<dyn VideoRecorderSession>,
    mut muxer: QuickTimeMovMuxer<BufWriter<std::fs::File>>,
    audio_rx: Receiver<MovAudioChunk>,
    has_audio: bool,
    params: MovSessionParams,
    stop_requested: Arc<AtomicBool>,
    abort_requested: Arc<AtomicBool>,
    timeout_ms: Arc<Mutex<Duration>>,
    health: Arc<Mutex<Option<String>>>,
) -> MovMuxOutcome {
    let mut origin_boottime_us: Option<i64> = None;
    let mut last_video_rel_pts_us: Option<i64> = None;
    let mut last_audio_rel_pts_us: Option<i64> = None;
    let mut pending_audio: VecDeque<MovAudioChunk> = VecDeque::with_capacity(64);
    let mut eos_sent = false;
    let mut eos_deadline: Option<Instant> = None;
    let mut video_eos_reached = false;
    let mut audio_disconnected = !has_audio;
    let mut mux_error: Option<String> = None;

    let bytes_per_audio_frame = usize::from(params.channel_count.max(1)) * usize::from(params.bit_depth.bits() / 8);

    while !abort_requested.load(Ordering::Acquire) {
        if stop_requested.load(Ordering::Acquire) && !eos_sent {
            eos_sent = true;
            let limit = *timeout_ms.lock().unwrap_or_else(PoisonError::into_inner);
            eos_deadline = Some(Instant::now() + limit);
            if let Err(err) = session.signal_video_end_of_stream() {
                mux_error = Some(err.to_string());
                break;
            }
        }
        if let Some(deadline) = eos_deadline
            && Instant::now() >= deadline
        {
            break;
        }

        if let VideoRecorderRuntimeState::Failed(err) = session.poll_state() {
            mux_error = Some(err.to_string());
            break;
        }

        // Вычитываем все накопившиеся аудиочанки из канала перед опросом видеопакета.
        if !audio_disconnected {
            loop {
                match audio_rx.try_recv() {
                    Ok(chunk) => {
                        if let Some(origin) = origin_boottime_us {
                            if let Err(err) = write_aligned_audio(
                                &mut muxer,
                                &chunk,
                                origin,
                                params.sample_rate_hz,
                                bytes_per_audio_frame,
                                &mut last_audio_rel_pts_us,
                            ) {
                                mux_error = Some(err);
                                break;
                            }
                        } else {
                            if pending_audio.len() > 256 {
                                pending_audio.pop_front();
                            }
                            pending_audio.push_back(chunk);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        audio_disconnected = true;
                        break;
                    }
                }
            }
            if mux_error.is_some() {
                break;
            }
        }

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
                            // Как только пришёл 1-й видеокадр — выравниваем и сбрасываем буфер аудио.
                            while let Some(chunk) = pending_audio.pop_front() {
                                if let Err(err) = write_aligned_audio(
                                    &mut muxer,
                                    &chunk,
                                    pkt.pts_us,
                                    params.sample_rate_hz,
                                    bytes_per_audio_frame,
                                    &mut last_audio_rel_pts_us,
                                ) {
                                    mux_error = Some(err);
                                    break;
                                }
                            }
                            pkt.pts_us
                        }
                    };
                    if mux_error.is_some() {
                        break;
                    }
                    let mut rel_pts_us = (pkt.pts_us - origin).max(0);
                    if let Some(prev) = last_video_rel_pts_us
                        && rel_pts_us <= prev
                    {
                        rel_pts_us = prev + 1;
                    }
                    if let Err(err) = muxer.write_video_frame(rel_pts_us, pkt.is_keyframe, &pkt.payload) {
                        mux_error = Some(err.to_string());
                        break;
                    }
                    last_video_rel_pts_us = Some(rel_pts_us);
                }
                Ok(VideoPacketPoll::Empty) => {}
                Ok(VideoPacketPoll::EndOfStream) => {
                    video_eos_reached = true;
                    break;
                }
                Err(err) => {
                    mux_error = Some(err.to_string());
                    break;
                }
            }
        } else if eos_sent && audio_disconnected {
            break;
        }
    }

    if abort_requested.load(Ordering::Acquire) || mux_error.is_some() {
        if let Some(err) = &mux_error {
            *health.lock().unwrap_or_else(PoisonError::into_inner) = Some(err.clone());
        }
        muxer.abort();
        drop(muxer);
        session.abort();
        return MovMuxOutcome {
            result: Err(VideoEncoderPortError::FinalizeFailed {
                reason: mux_error.unwrap_or_else(|| "запись .mov прервана".to_owned()),
            }),
        };
    }

    // После EOS видео подбираем хвост аудио, если поток аудио ещё закрывается.
    if let Some(origin) = origin_boottime_us
        && !audio_disconnected
    {
        while let Ok(chunk) = audio_rx.try_recv() {
            let _ = write_aligned_audio(
                &mut muxer,
                &chunk,
                origin,
                params.sample_rate_hz,
                bytes_per_audio_frame,
                &mut last_audio_rel_pts_us,
            );
        }
    }

    let video_frames = muxer.video_frames_written();
    let audio_frames = muxer.audio_frames_written();
    let final_size = match muxer.finish() {
        Ok(size) => size,
        Err(err) => {
            muxer.abort();
            drop(muxer);
            session.abort();
            return MovMuxOutcome {
                result: Err(VideoEncoderPortError::FinalizeFailed {
                    reason: err.to_string(),
                }),
            };
        }
    };
    // Важно: явно закрываем `BufWriter<File>` / FD ДО публикации черновика в MediaStore.
    drop(muxer);

    let media_uri = match session.publish_mov_draft(final_size) {
        Ok(uri) => uri,
        Err(err) => {
            return MovMuxOutcome {
                result: Err(VideoEncoderPortError::FinalizeFailed {
                    reason: err.to_string(),
                }),
            };
        }
    };
    let file_path = match params.target {
        VideoOutputTarget::FilePath { path } => Some(path),
        VideoOutputTarget::MediaStore { .. } => None,
    };

    MovMuxOutcome {
        result: Ok(EncoderFinishStats {
            media_uri,
            file_path,
            file_size_bytes: final_size,
            encoded_video_frames: video_frames,
            encoded_audio_frames: audio_frames,
            container_finalized: video_eos_reached && final_size > 0,
        }),
    }
}

/// Выравнивает аудиочанк на `origin_boottime_us` (обрезает сэмплы до первого кадра видео с точностью до 1 семпла).
fn write_aligned_audio(
    muxer: &mut QuickTimeMovMuxer<BufWriter<std::fs::File>>,
    chunk: &MovAudioChunk,
    origin_boottime_us: i64,
    sample_rate_hz: u32,
    bytes_per_frame: usize,
    last_audio_rel_pts_us: &mut Option<i64>,
) -> Result<(), String> {
    if chunk.frames == 0 || chunk.pcm_bytes.is_empty() || bytes_per_frame == 0 {
        return Ok(());
    }
    let rel_start_us = chunk.pts_us - origin_boottime_us;
    let chunk_dur_us = (i64::from(chunk.frames) * 1_000_000) / i64::from(sample_rate_hz.max(1));
    if rel_start_us + chunk_dur_us <= 0 {
        return Ok(());
    }

    // Если самый первый аудиочанк начался позже первого видеокадра (`rel_start_us > 0`),
    // добавляем в начало LPCM-дорожки тишину от `pts_us = 0` до `rel_start_us`: иначе
    // у .mov-дорожки без edit-list старт PCM трактуется как `t = 0` и звук смещается влево.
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
                    .map_err(|err| err.to_string())?;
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
        .map_err(|err| err.to_string())?;
    *last_audio_rel_pts_us = Some(pts_us);
    Ok(())
}
