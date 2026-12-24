//! Звуковая дорожка `.mp4`: PCM приложения → `ffmpeg -c:a aac` → пакеты `AudioEncodedPacket`.
//!
//! Метки пакетов считаются по номеру пакета: вход выровнен по первому кадру видео ([`PcmTimeline`]), поэтому пакет `k`
//! кодирует отсчёты с `k * 1024 - priming`. Приложение вычитает `priming` из метки и пишет в файл, сколько отсчётов
//! плееру пропустить, поэтому метка пакета здесь — `первый кадр + (k * 1024 + priming)`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use shell_contract::video_recorder::{AudioEncodedPacket, AudioPacketPoll, VideoRecorderFailure};

use super::adts::{AacFrame, AdtsSplitter, SAMPLES_PER_AAC_FRAME};
use super::command::audio_args;
use super::config::DesktopRecorderConfig;
use super::outbox::{Outbox, Taken};
use super::pcm_timeline::PcmTimeline;
use super::process::{self, CodecPipe, PipeSink};
use super::video_stream::{Pacing, mid_stream};

/// Формат дорожки из заказа приложения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AudioTrackFormat {
    pub sample_rate_hz: u32,
    pub channel_count: u16,
    pub bitrate_bps: u32,
}

enum Encoded {
    Config([u8; 2]),
    Frame(Vec<u8>),
}

struct AacSink {
    splitter: AdtsSplitter,
    frames: Vec<AacFrame>,
    config_sent: bool,
    outbox: Arc<Outbox<Encoded>>,
}

impl PipeSink for AacSink {
    fn output(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.splitter.push(bytes, &mut self.frames)?;
        for frame in self.frames.drain(..) {
            if !std::mem::replace(&mut self.config_sent, true) {
                self.outbox.push(Encoded::Config(frame.audio_specific_config));
            }
            self.outbox.push(Encoded::Frame(frame.payload));
        }
        Ok(())
    }

    fn end(mut self, outcome: Result<(), String>, _: u64) {
        match outcome.and_then(|()| self.splitter.finish()) {
            Ok(()) => self.outbox.complete(),
            Err(reason) => self.outbox.fail(format!("кодер AAC: {reason}")),
        }
    }
}

struct Feed {
    timeline: PcmTimeline,
    audio_ended: bool,
    delivered: u64,
}

/// Работающий кодер звука одной записи.
pub(super) struct AudioStream {
    pipe: CodecPipe<Vec<u8>>,
    outbox: Arc<Outbox<Encoded>>,
    feed: Mutex<Feed>,
    format: AudioTrackFormat,
    priming_samples: u32,
    pacing: Pacing,
}

impl AudioStream {
    /// `pacing.lead` здесь считается в отсчётах.
    pub(super) fn start(
        config: &DesktopRecorderConfig,
        format: AudioTrackFormat,
        pacing: Pacing,
    ) -> Result<Self, String> {
        let args = audio_args(format.sample_rate_hz, format.channel_count, format.bitrate_bps);
        let spawned = process::spawn(&config.ffmpeg_program, &args, config.pipe_bytes.get())?;
        let outbox = Arc::new(Outbox::default());
        let sink = AacSink {
            splitter: AdtsSplitter::default(),
            frames: Vec::new(),
            config_sent: false,
            outbox: Arc::clone(&outbox),
        };
        Ok(Self {
            pipe: CodecPipe::start(spawned, sink)?,
            outbox,
            feed: Mutex::new(Feed {
                timeline: PcmTimeline::new(
                    format.sample_rate_hz,
                    format.channel_count,
                    config.audio_gap_tolerance_us(),
                ),
                audio_ended: false,
                delivered: 0,
            }),
            format,
            priming_samples: config.aac_priming_samples.get(),
            pacing,
        })
    }

    pub(super) fn push_pcm(&self, pcm: &[u8], pts_us: i64) {
        let mut feed = self.feed();
        let aligned = feed.timeline.push(pcm, pts_us);
        self.send(aligned);
    }

    /// Первый кадр видео принят: с его метки начинается звук дорожки.
    pub(super) fn start_at(&self, origin_us: i64) {
        let mut feed = self.feed();
        let aligned = feed.timeline.start_at(origin_us);
        self.send(aligned);
        if feed.audio_ended {
            self.pipe.close_input();
        }
    }

    /// Приложение кончило звук. До первого кадра видео вход ещё открыт: куски ждут начала шкалы.
    pub(super) fn end_audio(&self) {
        let mut feed = self.feed();
        feed.audio_ended = true;
        if feed.timeline.origin_us().is_some() {
            self.pipe.close_input();
        }
    }

    /// Конец записи: больше не будет ни звука, ни кадра.
    pub(super) fn close_input(&self) {
        let _feed = self.feed();
        self.pipe.close_input();
    }

    fn send(&self, aligned: Vec<u8>) {
        if !aligned.is_empty() && self.outbox.failure().is_none() {
            self.pipe.feed(aligned);
        }
    }

    pub(super) fn failure(&self) -> Option<String> {
        self.outbox.failure()
    }

    pub(super) fn drained(&self) -> Result<(), String> {
        match self.outbox.take(Duration::ZERO) {
            Taken::Completed => Ok(()),
            Taken::Failed(reason) => Err(reason),
            Taken::Empty => Err("кодер AAC ещё не кончил поток".to_owned()),
            Taken::Packet(_) => Err("из кодера AAC забраны не все пакеты".to_owned()),
        }
    }

    pub(super) fn poll(&self, timeout: Duration) -> Result<AudioPacketPoll, VideoRecorderFailure> {
        let wait = match self.pacing {
            Pacing::Live => timeout,
            Pacing::Stepped { lead, wait } => {
                let feed = self.feed();
                let needed = (feed.delivered + 1)
                    .saturating_mul(SAMPLES_PER_AAC_FRAME)
                    .saturating_add(lead);
                let due = self.pipe.input_closed() || feed.timeline.frames_out() >= needed;
                if !due && self.outbox.failure().is_none() {
                    return Ok(AudioPacketPoll::Empty);
                }
                wait
            }
        };
        match self.outbox.take(wait) {
            Taken::Packet(encoded) => self.packet(encoded).map(AudioPacketPoll::Packet),
            Taken::Empty => match self.pacing {
                Pacing::Live => Ok(AudioPacketPoll::Empty),
                Pacing::Stepped { .. } => {
                    self.pipe.kill();
                    Err(mid_stream(format!("кодер AAC молчит дольше {} мс", wait.as_millis())))
                }
            },
            Taken::Completed => Ok(AudioPacketPoll::EndOfStream),
            Taken::Failed(reason) => Err(mid_stream(reason)),
        }
    }

    fn packet(&self, encoded: Encoded) -> Result<AudioEncodedPacket, VideoRecorderFailure> {
        let mut feed = self.feed();
        let origin_us = feed
            .timeline
            .origin_us()
            .ok_or_else(|| mid_stream("пакет AAC раньше первого кадра видео".to_owned()))?;
        let pts_us = packet_pts_us(
            origin_us,
            feed.delivered,
            self.priming_samples,
            self.format.sample_rate_hz,
        );
        match encoded {
            Encoded::Config(config) => Ok(AudioEncodedPacket {
                is_config: true,
                pts_us,
                sample_count: 0,
                payload: config.to_vec(),
            }),
            Encoded::Frame(payload) => {
                feed.delivered += 1;
                Ok(AudioEncodedPacket {
                    is_config: false,
                    pts_us,
                    sample_count: SAMPLES_PER_AAC_FRAME as u32,
                    payload,
                })
            }
        }
    }

    fn feed(&self) -> MutexGuard<'_, Feed> {
        self.feed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Метка пакета `index` (с нуля). Деление целое — как у приложения, когда оно вычитает `priming`.
fn packet_pts_us(origin_us: i64, index: u64, priming_samples: u32, sample_rate_hz: u32) -> i64 {
    let samples = index
        .saturating_mul(SAMPLES_PER_AAC_FRAME)
        .saturating_add(u64::from(priming_samples));
    let offset_us = u128::from(samples) * 1_000_000 / u128::from(sample_rate_hz.max(1));
    origin_us.saturating_add(i64::try_from(offset_us).unwrap_or(i64::MAX))
}
