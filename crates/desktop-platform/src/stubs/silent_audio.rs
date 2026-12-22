//! Микрофон источника без звука: поток тишины в темпе часов приложения.
//!
//! Приложение пишет видео со звуковой дорожкой и отказ открыть микрофон считает отказом всей записи: без этого на
//! сцене, снятой без видео (звука в ней нет), запись не начиналась бы вовсе. Тишина идёт блоками не раньше, чем их
//! можно было бы записать по часам приложения; о том, что звук не настоящий, говорит пометка.
//!
//! Часы приложения могут стоять (заморозка): чтение тогда не висит, а через [`READ_GIVE_UP`] настоящего времени
//! отдаёт пустой ответ, чтобы поток записи успел заметить просьбу остановиться.

use std::time::Duration;

use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind};
use shell_contract::audio_capture::{
    AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream, AudioPlaybackCoexistenceState,
    AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};
use shell_contract::time_source::{SharedTimeSource, TimeSource};
use shell_contract::turns::Wait;

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Ключ пометки «звука нет».
pub const SILENCE_NOTICE_KEY: &str = "recording.audio";
/// Текст пометки «звука нет».
pub const SILENCE_NOTICE_TEXT: &str = "звука у источника нет: в записи идёт тишина";
/// Длина одного блока тишины: столько же отдаёт за раз микрофон сцены.
const SILENCE_BLOCK: Duration = Duration::from_millis(20);
/// Дольше этого ПО НАСТОЯЩИМ часам чтение блока не ждёт: столько же берёт звук сцены.
const READ_GIVE_UP: Duration = Duration::from_millis(50);

/// `AudioCaptureService` источника без звука.
pub struct SilentAudioCapture {
    journal: RunJournal,
    notices: NoticeBoard,
    time: SharedTimeSource,
}

impl SilentAudioCapture {
    /// `time` — часы приложения: по ним идёт тишина и стоят её метки.
    pub fn new(journal: RunJournal, notices: NoticeBoard, time: SharedTimeSource) -> Self {
        Self { journal, notices, time }
    }
}

impl AudioCaptureService for SilentAudioCapture {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        let detail = format!("тишина: {} Гц, каналов {}", spec.sample_rate_hz, spec.channel_count);
        self.journal
            .record(StubService::AudioCapture, "open_stream", &detail, StubOutcome::Accepted);
        self.notices.raise(Notice {
            key: NoticeKey::new(SILENCE_NOTICE_KEY),
            kind: NoticeKind::Unavailable,
            text: SILENCE_NOTICE_TEXT.to_owned(),
        });
        let encoding = if spec.prefer_24bit {
            AudioSampleEncoding::Pcm24PackedLe
        } else {
            AudioSampleEncoding::Pcm16Le
        };
        Ok(Box::new(SilentStream {
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source: spec.source,
                device_name: Some("тишина".to_owned()),
                ..AudioRouteInfo::default()
            },
            encoding,
            sample_rate_hz: spec.sample_rate_hz,
            channel_count: spec.channel_count,
            next_ns: boottime_ns(self.time.as_ref())?,
            time: self.time.clone(),
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        self.journal
            .record(StubService::AudioCapture, "query_coexistence", "", StubOutcome::Done);
        AudioPlaybackCoexistenceState::default()
    }
}

/// Открытый поток тишины.
struct SilentStream {
    route: AudioRouteInfo,
    encoding: AudioSampleEncoding,
    sample_rate_hz: u32,
    channel_count: u8,
    /// Где кончается отданное на `CLOCK_BOOTTIME` часов приложения, нс.
    next_ns: i64,
    time: SharedTimeSource,
}

impl AudioCaptureStream for SilentStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }

    fn encoding(&self) -> AudioSampleEncoding {
        self.encoding
    }

    fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    fn channel_count(&self) -> u8 {
        self.channel_count
    }

    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        let block_ns = u64::try_from(SILENCE_BLOCK.as_nanos()).unwrap_or(u64::MAX);
        let frames = block_ns.saturating_mul(u64::from(self.sample_rate_hz)) / 1_000_000_000;
        let start_ns = self.next_ns;
        let end_ns = start_ns.saturating_add(i64::try_from(block_ns).unwrap_or(i64::MAX));
        // Микрофон отдаёт блок, только записав его целиком. Срок — по часам приложения, а спим по настоящим столько,
        // сколько они разрешают, и проснувшись сверяемся заново.
        // Предел ожидания — настоящее время (под пошаговым водителем — его часы).
        let waiting = Wait::begin_limited(READ_GIVE_UP);
        loop {
            let wait_ns = end_ns.saturating_sub(boottime_ns(self.time.as_ref())?);
            if wait_ns <= 0 {
                break;
            }
            if waiting.expired() {
                out_bytes.clear();
                return Ok(AudioReadStatus {
                    frames_read: 0,
                    bytes_read: 0,
                    timestamp_boottime_ns: start_ns,
                    timestamp_available: false,
                });
            }
            let remaining = Duration::from_nanos(wait_ns.unsigned_abs());
            waiting.pause(self.time.real_wait(remaining));
        }
        self.next_ns = end_ns;
        let bytes = frames
            .saturating_mul(self.encoding.bytes_per_sample() as u64)
            .saturating_mul(u64::from(self.channel_count));
        let length = usize::try_from(bytes).map_err(|error| AudioCaptureError::ReadFailed {
            reason: error.to_string(),
        })?;
        out_bytes.clear();
        out_bytes.resize(length, 0);
        Ok(AudioReadStatus {
            frames_read: u32::try_from(frames).map_err(|error| AudioCaptureError::ReadFailed {
                reason: error.to_string(),
            })?,
            bytes_read: length,
            timestamp_boottime_ns: start_ns,
            // Метка выведена из темпа, а не получена от системы звука.
            timestamp_available: false,
        })
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

/// Часы меток звука; отказ чтения — ошибка потока, а не молчаливый ноль.
fn boottime_ns(time: &dyn TimeSource) -> Result<i64, AudioCaptureError> {
    time.boottime()
        .map(|now| now.as_nanos())
        .map_err(|error| AudioCaptureError::ReadFailed {
            reason: error.to_string(),
        })
}
