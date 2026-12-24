//! Видеопоток записи: готовые кадры → `ffmpeg` → пакеты `VideoEncodedPacket` для муксера приложения.
//!
//! Инварианты:
//! * `ffmpeg` времени не знает: метки пакетов — очередь меток кадров в порядке приёма, один кадр = один access unit
//!   (B-кадров нет). Разошлось число кадров и пакетов — ошибка записи с числами;
//! * пакет конфигурации (наборы параметров из потока) отдаётся ровно один раз, перед первым кадром: муксер дописывает
//!   конфигурацию, повтор задвоил бы её. Наборы, сменившиеся посреди записи, — ошибка;
//! * в пошаговом прогоне момент прихода пакета от внешнего процесса случаен, поэтому пакет `n` отдаётся не раньше, чем
//!   приняты `n + lead` кадров, и тогда его ждут по-настоящему: порядок пакетов относительно кадров повторяется.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use shell_contract::ready_frame::ReadyFrame;
use shell_contract::video_recorder::{VideoCodecKind, VideoEncodedPacket, VideoPacketPoll, VideoRecorderFailure};

use super::bitstream::{AccessUnit, AccessUnitSplitter};
use super::command::{VideoStreamFormat, video_args};
use super::config::DesktopRecorderConfig;
use super::outbox::{Outbox, Taken};
use super::process::{self, CodecPipe, PipeChunk, PipeSink};

/// Как отдавать пакеты приложению.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pacing {
    /// Живой темп: пакет отдаётся, как только пришёл.
    Live,
    /// Пошаговый прогон: пакет `n` — после приёма `n + lead` кадров (отсчётов звука), ожидание настоящее, до `wait`.
    Stepped { lead: u64, wait: Duration },
}

/// Кадр в очереди на запись в трубу.
struct QueuedFrame(ReadyFrame);

impl PipeChunk for QueuedFrame {
    fn bytes(&self) -> &[u8] {
        self.0.memory.bytes()
    }
}

/// Что достаёт из потока читающая сторона.
#[derive(Debug, PartialEq, Eq)]
enum Encoded {
    Config(Vec<u8>),
    Frame { payload: Vec<u8>, is_keyframe: bool },
}

/// Разбор выхода кодера.
struct VideoSink {
    splitter: AccessUnitSplitter,
    units: Vec<AccessUnit>,
    parameter_sets: Option<Vec<u8>>,
    frames_cut: u64,
    outbox: Arc<Outbox<Encoded>>,
}

impl VideoSink {
    fn new(codec: VideoCodecKind, outbox: Arc<Outbox<Encoded>>) -> Self {
        Self {
            splitter: AccessUnitSplitter::new(codec),
            units: Vec::new(),
            parameter_sets: None,
            frames_cut: 0,
            outbox,
        }
    }

    fn deliver_units(&mut self) -> Result<(), String> {
        for unit in self.units.drain(..) {
            match &self.parameter_sets {
                None if unit.parameter_sets.is_empty() => {
                    return Err("первый кадр потока пришёл без наборов параметров".to_owned());
                }
                None => {
                    self.parameter_sets = Some(unit.parameter_sets.clone());
                    self.outbox.push(Encoded::Config(unit.parameter_sets));
                }
                // Кодер повторяет наборы на каждом ключевом кадре; отличающиеся в файл уже не записать.
                Some(first) if !unit.parameter_sets.is_empty() && *first != unit.parameter_sets => {
                    return Err(format!(
                        "кодер сменил наборы параметров посреди записи на кадре {}",
                        self.frames_cut + 1
                    ));
                }
                Some(_) => {}
            }
            self.frames_cut += 1;
            self.outbox.push(Encoded::Frame {
                payload: unit.payload,
                is_keyframe: unit.is_keyframe,
            });
        }
        Ok(())
    }

    fn finish(&mut self, frames_written: u64) -> Result<(), String> {
        self.splitter.finish(&mut self.units);
        self.deliver_units()?;
        if self.frames_cut != frames_written {
            return Err(format!(
                "кодер отдал {} пакетов на {frames_written} кадров",
                self.frames_cut
            ));
        }
        Ok(())
    }
}

impl PipeSink for VideoSink {
    fn output(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.splitter.push(bytes, &mut self.units);
        self.deliver_units()
    }

    fn end(mut self, outcome: Result<(), String>, chunks_written: u64) {
        match outcome.and_then(|()| self.finish(chunks_written)) {
            Ok(()) => self.outbox.complete(),
            Err(reason) => self.outbox.fail(reason),
        }
    }
}

#[derive(Debug, Default)]
struct Timeline {
    /// Метки принятых, ещё не отданных пакетом кадров, мкс.
    pts_us: VecDeque<i64>,
    accepted: u64,
    delivered: u64,
}

/// Работающий видеокодер одной записи.
pub(super) struct VideoStream {
    pipe: CodecPipe<QueuedFrame>,
    outbox: Arc<Outbox<Encoded>>,
    timeline: Mutex<Timeline>,
    pacing: Pacing,
}

impl VideoStream {
    pub(super) fn start(
        config: &DesktopRecorderConfig,
        format: &VideoStreamFormat,
        pacing: Pacing,
    ) -> Result<Self, String> {
        let args = video_args(&config.video_encoder, config.encoder_async_depth.get(), format);
        let spawned = process::spawn(&config.ffmpeg_program, &args, config.pipe_bytes.get())?;
        let outbox = Arc::new(Outbox::default());
        let pipe = CodecPipe::start(spawned, VideoSink::new(format.codec, Arc::clone(&outbox)))?;
        Ok(Self {
            pipe,
            outbox,
            timeline: Mutex::new(Timeline::default()),
            pacing,
        })
    }

    /// Отдаёт кадр кодеру. Упавший кодер кадр не получает — тот сразу отпускается, рендер не встаёт.
    pub(super) fn submit(&self, frame: ReadyFrame) {
        if self.outbox.failure().is_some() {
            return;
        }
        {
            // Метка встаёт в очередь ДО кадра в трубе: пакет не может обогнать свою метку.
            let mut timeline = self.timeline();
            timeline.pts_us.push_back(frame.pts_ns / 1_000);
            timeline.accepted += 1;
        }
        self.pipe.feed(QueuedFrame(frame));
    }

    /// Отменяет запись с причиной (кадр не той раскладки).
    pub(super) fn fail(&self, reason: String) {
        self.outbox.fail(reason);
        self.pipe.kill();
    }

    pub(super) fn close_input(&self) {
        if !self.pipe.input_closed() && self.timeline().accepted == 0 {
            // На пустом входе `ffmpeg` падает со своими словами, а причина проста: кадров не было. Отказ объявляется
            // раньше, чем он успеет заговорить.
            self.fail("рендер не отдал кодеру ни одного кадра".to_owned());
        }
        self.pipe.close_input();
    }

    pub(super) fn failure(&self) -> Option<String> {
        self.outbox.failure()
    }

    /// Кончился ли поток штатно и забраны ли все пакеты: только тогда файл можно публиковать.
    pub(super) fn drained(&self) -> Result<(), String> {
        match self.outbox.take(Duration::ZERO) {
            Taken::Completed => Ok(()),
            Taken::Failed(reason) => Err(reason),
            Taken::Empty => Err("кодер видео ещё не кончил поток".to_owned()),
            Taken::Packet(_) => Err("из кодера видео забраны не все пакеты".to_owned()),
        }
    }

    /// Очередной пакет. `timeout` — сколько ждать в живом темпе.
    pub(super) fn poll(&self, timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        let wait = match self.pacing {
            Pacing::Live => timeout,
            Pacing::Stepped { lead, wait } => {
                let timeline = self.timeline();
                let due = self.pipe.input_closed() || timeline.accepted > timeline.delivered.saturating_add(lead);
                if !due && self.outbox.failure().is_none() {
                    return Ok(VideoPacketPoll::Empty);
                }
                wait
            }
        };
        match self.outbox.take(wait) {
            Taken::Packet(encoded) => self.packet(encoded).map(VideoPacketPoll::Packet),
            Taken::Empty => match self.pacing {
                Pacing::Live => Ok(VideoPacketPoll::Empty),
                Pacing::Stepped { .. } => {
                    self.pipe.kill();
                    Err(mid_stream(format!("кодер видео молчит дольше {} мс", wait.as_millis())))
                }
            },
            Taken::Completed => Ok(VideoPacketPoll::EndOfStream),
            Taken::Failed(reason) => Err(mid_stream(reason)),
        }
    }

    fn packet(&self, encoded: Encoded) -> Result<VideoEncodedPacket, VideoRecorderFailure> {
        let mut timeline = self.timeline();
        let no_timestamp = || mid_stream("пакетов кодера больше, чем принятых кадров".to_owned());
        match encoded {
            Encoded::Config(payload) => Ok(VideoEncodedPacket {
                is_config: true,
                is_keyframe: false,
                pts_us: timeline.pts_us.front().copied().ok_or_else(no_timestamp)?,
                payload,
            }),
            Encoded::Frame { payload, is_keyframe } => {
                let pts_us = timeline.pts_us.pop_front().ok_or_else(no_timestamp)?;
                timeline.delivered += 1;
                Ok(VideoEncodedPacket {
                    is_config: false,
                    is_keyframe,
                    pts_us,
                    payload,
                })
            }
        }
    }

    fn timeline(&self) -> MutexGuard<'_, Timeline> {
        self.timeline.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) fn mid_stream(reason: String) -> VideoRecorderFailure {
    VideoRecorderFailure::EncoderFailedMidStream { reason }
}
