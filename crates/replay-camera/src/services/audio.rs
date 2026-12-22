//! Звук сцены вместо микрофона за контрактом [`AudioCaptureService`].
//!
//! Поток звука непрерывен на часах ПК, как у микрофона: блоки сцены отдаются байт в байт с меткой `leg.to_pc` и не
//! раньше, чем их можно было бы записать; где звука у сцены нет (дыра, стык витков, замерший последний кадр) — тишина
//! той же длины, чтобы дорожка записи не сжималась. На стоп-кадре — тоже тишина.
//!
//! Формат — записанный в сцене: другую частоту дискретизации дать нечем (ошибка открытия), число каналов и ширину
//! отсчёта поток объявляет свои, и звуковая обработка приводит их сама.

use std::sync::Arc;
use std::time::Duration;

use camera_source::NoticeKind;
use raw_series::scene::{AudioFormat, AudioTimeSource};
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureBackendKind, AudioCaptureError, AudioCaptureService, AudioCaptureSpec,
    AudioCaptureStream, AudioInputSource, AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo,
    AudioSampleEncoding,
};
use shell_contract::time_source::TimeSource;
use shell_contract::turns;

use super::Context;
use super::audio_track::{TrackBlock, duration_of};
use crate::timeline::{LegId, LegKind, SceneName};

/// Как долго чтение спит, прежде чем снова посмотреть на шкалу: столько же реагирует на новый отрезок.
const READ_POLL: Duration = Duration::from_millis(5);
/// Дольше этого (по настоящим часам, под пошаговым водителем — по часам сцены) чтение блока не ждёт: на стоящих или
/// очень медленных часах сцены поток звука получает пустой ответ и успевает заметить просьбу остановиться.
const READ_GIVE_UP: Duration = Duration::from_millis(50);

pub(super) struct SceneMicrophone {
    context: Arc<Context>,
}

impl SceneMicrophone {
    pub(super) fn new(context: Arc<Context>) -> Self {
        Self { context }
    }

    /// Формат, который записан в том месте сцены, что играет сейчас (или в первой сцене со звуком).
    fn recorded_format(&self) -> Option<AudioFormat> {
        let playing = self.context.current().and_then(|(leg, scene)| {
            let scene_ns = leg.to_scene(self.context.time.boottime_ns().max(leg.pc_start_ns));
            scene.audio.as_ref()?.format_at(scene_ns)
        });
        playing.or_else(|| {
            self.context
                .scenes
                .iter()
                .find_map(|scene| scene.audio.as_ref()?.format_at(i64::MIN))
        })
    }

    /// Пометки о том, чем открытый поток отличается от просьбы приложения.
    fn note_differences(&self, spec: &AudioCaptureSpec, format: &AudioFormat) {
        if spec.channel_count != format.channel_count {
            self.context.raise(
                "audio.channels",
                NoticeKind::Mismatch,
                format!(
                    "звук сцены записан в {} канала(ов), просили {}: приводит обработка звука",
                    format.channel_count, spec.channel_count
                ),
            );
        }
        if spec.backend == AudioCaptureBackendKind::VendorCamcorder
            && format.backend != AudioActualBackend::AudioRecordCamcorder
        {
            self.context.raise(
                "audio.backend",
                NoticeKind::NotFulfilled,
                "просили звук с обработкой производителя, в сцене записан сырой звук",
            );
        }
        if spec.source != AudioInputSource::Auto && spec.source != format.source {
            self.context.raise(
                "audio.source",
                NoticeKind::NotFulfilled,
                "просили другой микрофон: играет тот, что записан в сцене",
            );
        }
    }
}

impl AudioCaptureService for SceneMicrophone {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        let format = self.recorded_format().ok_or_else(|| AudioCaptureError::OpenFailed {
            reason: "в сцене нет звука".to_owned(),
        })?;
        if format.sample_rate_hz != spec.sample_rate_hz {
            return Err(AudioCaptureError::OpenFailed {
                reason: format!(
                    "звук сцены записан с частотой {} Гц, а просят {} Гц",
                    format.sample_rate_hz, spec.sample_rate_hz
                ),
            });
        }
        self.note_differences(spec, &format);
        Ok(Box::new(SceneMicrophoneStream {
            context: Arc::clone(&self.context),
            format,
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source: format.source,
                actual_backend: format.backend,
                device_name: Some("звук сцены".to_owned()),
                ..AudioRouteInfo::default()
            },
            next_pc_ns: self.context.time.boottime_ns(),
            position: None,
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

/// Место в дорожке идущего отрезка.
struct Position {
    leg: LegId,
    scene: SceneName,
    next_block: usize,
}

/// Что отдать следующим.
enum Upcoming {
    /// Блок сцены, начинающийся на часах ПК в `pc_ns`.
    Block { block: TrackBlock, pc_ns: i64 },
    /// Тишина не длиннее `length_ns`.
    Silence { length_ns: i64 },
}

struct SceneMicrophoneStream {
    context: Arc<Context>,
    format: AudioFormat,
    route: AudioRouteInfo,
    /// Где кончается отданный звук на часах ПК.
    next_pc_ns: i64,
    position: Option<Position>,
}

impl SceneMicrophoneStream {
    /// Что следует за отданным — по шкале на этот момент. Блоки, чьё время уже занято тишиной, пропускает.
    fn upcoming(&mut self) -> Upcoming {
        let silence_ns = nanos(self.context.config.audio_silence_block);
        let tolerance_ns = nanos(self.context.config.audio_gap_tolerance);
        let silence = Upcoming::Silence { length_ns: silence_ns };
        let Some((leg, scene)) = self.context.current() else {
            return silence;
        };
        // Мир застыл — и звук тоже: тишина, пока сцена не пойдёт дальше.
        if matches!(leg.kind, LegKind::Still { .. }) {
            return silence;
        }
        let Some(track) = &scene.audio else { return silence };
        let position = match &mut self.position {
            Some(position) if position.leg == leg.id => position,
            slot => slot.insert(Position {
                leg: leg.id,
                scene: leg.scene.clone(),
                next_block: track.first_at_or_after(leg.scene_start_ns),
            }),
        };
        while let Some(&block) = track.blocks.get(position.next_block) {
            let pc_ns = leg.to_pc(block.block.time.as_nanos());
            if leg.pc_end_ns.is_some_and(|end| pc_ns >= end) {
                break;
            }
            let length_ns = nanos(duration_of(u64::from(block.block.frames), block.format.sample_rate_hz));
            // Формат сменился внутри сцены: объявленный потоком поток менять нельзя.
            let foreign = block.format != self.format;
            if foreign {
                self.context.raise(
                    "audio.format",
                    NoticeKind::Mismatch,
                    "часть звука сцены записана в другом формате и заменена тишиной",
                );
            }
            if foreign || pc_ns + length_ns <= self.next_pc_ns - tolerance_ns {
                position.next_block += 1;
                continue;
            }
            let gap_ns = pc_ns - self.next_pc_ns;
            let allowed_ns = if block.follows_gap { 0 } else { tolerance_ns };
            // Меньше одного звукового кадра тишины не бывает.
            if gap_ns > allowed_ns.max(nanos(duration_of(1, self.format.sample_rate_hz))) {
                return Upcoming::Silence {
                    length_ns: gap_ns.min(silence_ns),
                };
            }
            return Upcoming::Block { block, pc_ns };
        }
        silence
    }

    /// Байты блока из дорожки той сцены, где стоит курсор; блок считается отданным.
    fn take_block(&mut self, block: &TrackBlock) -> Result<Vec<u8>, AudioCaptureError> {
        let failed = |reason: String| AudioCaptureError::ReadFailed { reason };
        let position = self
            .position
            .as_mut()
            .ok_or_else(|| failed("курсор звука пропал".to_owned()))?;
        let track = self
            .context
            .scene(&position.scene)
            .and_then(|scene| scene.audio.as_ref())
            .ok_or_else(|| failed("дорожка сцены пропала".to_owned()))?;
        let bytes = track
            .audio
            .read_block(&block.block)
            .map_err(|error| failed(error.to_string()))?;
        position.next_block += 1;
        Ok(bytes)
    }
}

impl AudioCaptureStream for SceneMicrophoneStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }

    fn encoding(&self) -> AudioSampleEncoding {
        self.format.encoding
    }

    fn sample_rate_hz(&self) -> u32 {
        self.format.sample_rate_hz
    }

    fn channel_count(&self) -> u8 {
        self.format.channel_count
    }

    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        // Одно ожидание на всё чтение блока. Под пошаговым водителем поток звука — участник очереди ходов: он отдаёт
        // ход, пока часы сцены не дойдут до конца блока, и предел ожидания идёт по тем же часам.
        let wait = turns::Wait::begin_limited(READ_GIVE_UP);
        loop {
            let upcoming = self.upcoming();
            let rate = self.format.sample_rate_hz;
            let (start_pc_ns, frames) = match &upcoming {
                Upcoming::Block { block, pc_ns } => (*pc_ns, u64::from(block.block.frames)),
                Upcoming::Silence { length_ns } => {
                    let frames = (length_ns.unsigned_abs() * u64::from(rate) + 500_000_000) / 1_000_000_000;
                    (self.next_pc_ns, frames.max(1))
                }
            };
            let end_pc_ns = start_pc_ns + nanos(duration_of(frames, rate));
            // Микрофон отдаёт блок, только записав его целиком.
            let wait_ns = end_pc_ns - self.context.time.boottime_ns();
            if wait_ns > 0 {
                if wait.expired() {
                    out_bytes.clear();
                    return Ok(AudioReadStatus {
                        frames_read: 0,
                        bytes_read: 0,
                        timestamp_boottime_ns: self.next_pc_ns,
                        timestamp_available: false,
                    });
                }
                let remaining = Duration::from_nanos(wait_ns.unsigned_abs());
                wait.pause(self.context.time.real_wait(remaining).min(READ_POLL));
                continue;
            }
            let (bytes, time_source) = match &upcoming {
                Upcoming::Block { block, .. } => (self.take_block(block)?, block.block.time_source),
                Upcoming::Silence { .. } => {
                    // До первого показа тишина ожидаема; после — это место, где у сцены звука нет.
                    if self.context.timeline.current().is_some() {
                        self.context.raise(
                            "audio.silence",
                            NoticeKind::Unavailable,
                            "где у сцены нет звука (дыра, стык витков, последний кадр), идёт тишина",
                        );
                    }
                    let length =
                        frames * self.format.encoding.bytes_per_sample() as u64 * u64::from(self.format.channel_count);
                    let length = usize::try_from(length).map_err(|error| AudioCaptureError::ReadFailed {
                        reason: error.to_string(),
                    })?;
                    (vec![0; length], AudioTimeSource::Extrapolated)
                }
            };
            self.next_pc_ns = end_pc_ns;
            let frames_read = u32::try_from(frames).map_err(|error| AudioCaptureError::ReadFailed {
                reason: error.to_string(),
            })?;
            out_bytes.clear();
            out_bytes.extend_from_slice(&bytes);
            return Ok(AudioReadStatus {
                frames_read,
                bytes_read: bytes.len(),
                timestamp_boottime_ns: start_pc_ns,
                timestamp_available: time_source == AudioTimeSource::Platform,
            });
        }
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

fn nanos(duration: Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}
