//! Заглушки захвата звука для сквозных тестов видео: синусный «микрофон» с журналом открытий и приёмник PCM-чанков.

use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream, AudioInputSource,
    AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};
use shell_contract::video_recorder::{AudioPcmQueue, VideoRecorderFailure};

pub(super) struct FakeAudioPcmQueue {
    pub(super) chunks: Mutex<Vec<(i64, usize)>>,
    pub(super) eos_signaled: AtomicBool,
}

impl FakeAudioPcmQueue {
    pub(super) fn new() -> Self {
        Self {
            chunks: Mutex::new(Vec::new()),
            eos_signaled: AtomicBool::new(false),
        }
    }
}

impl AudioPcmQueue for FakeAudioPcmQueue {
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        self.chunks.lock().unwrap().push((pts_us, pcm_i16_le.len()));
        Ok(())
    }

    fn signal_eos(&self) {
        self.eos_signaled.store(true, Ordering::SeqCst);
    }
}

/// Частота «микрофонного» синуса по умолчанию, Гц (проходит любой ФВЧ ветра).
pub(super) const DEFAULT_TONE_HZ: f64 = 1000.0;
/// Амплитуда «микрофонного» синуса (доля полной шкалы).
pub(super) const TONE_AMPLITUDE: f64 = 0.25;

pub(super) struct FakeAudioCaptureService {
    usb_connected: bool,
    bluetooth_connected: bool,
    a2dp_music_active: bool,
    origin_boottime_ns: i64,
    open_calls: AtomicU64,
    /// Частота синуса, который «слышит» микрофон.
    tone_hz: f64,
    /// Все параметры, с которыми открывали входной поток (какая аудиосистема, канал, источник).
    opened_specs: Mutex<Vec<AudioCaptureSpec>>,
    /// Сколько кусков звука отдали все потоки этого микрофона (общий счётчик на все открытия).
    chunks_read: Arc<AtomicU64>,
}

impl FakeAudioCaptureService {
    /// Микрофон без внешних устройств и без музыки по A2DP; синус `DEFAULT_TONE_HZ`.
    pub(super) fn new(origin_boottime_ns: i64) -> Self {
        Self {
            usb_connected: false,
            bluetooth_connected: false,
            a2dp_music_active: false,
            origin_boottime_ns,
            open_calls: AtomicU64::new(0),
            tone_hz: DEFAULT_TONE_HZ,
            opened_specs: Mutex::new(Vec::new()),
            chunks_read: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(super) fn with_bluetooth(mut self, connected: bool, a2dp_music_active: bool) -> Self {
        self.bluetooth_connected = connected;
        self.a2dp_music_active = a2dp_music_active;
        self
    }

    pub(super) fn with_tone_hz(mut self, tone_hz: f64) -> Self {
        self.tone_hz = tone_hz;
        self
    }

    /// Сколько кусков звука микрофон уже отдал потребителям (по ним тест ждёт, пока звук дошёл до файла).
    pub(super) fn chunks_read(&self) -> u64 {
        self.chunks_read.load(Ordering::SeqCst)
    }

    /// Параметры всех открытий входного потока по порядку.
    pub(super) fn opened_specs(&self) -> Vec<AudioCaptureSpec> {
        self.opened_specs.lock().unwrap().clone()
    }
}

pub(super) struct FakeAudioStream {
    route: AudioRouteInfo,
    encoding: AudioSampleEncoding,
    sample_rate_hz: u32,
    channel_count: u8,
    frame_cursor: u64,
    origin_boottime_ns: i64,
    tone_hz: f64,
    chunks_read: Arc<AtomicU64>,
}

impl AudioCaptureStream for FakeAudioStream {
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
        thread::sleep(Duration::from_millis(8));
        let frames = 960_usize;
        let bps = self.encoding.bytes_per_sample();
        let total_bytes = frames * usize::from(self.channel_count) * bps;
        out_bytes.clear();
        out_bytes.reserve(total_bytes);
        for f in 0..frames {
            let idx = self.frame_cursor + f as u64;
            let phase = 2.0 * PI * self.tone_hz * (idx as f64) / f64::from(self.sample_rate_hz);
            let s = TONE_AMPLITUDE * phase.sin();
            for _ in 0..self.channel_count {
                match self.encoding {
                    AudioSampleEncoding::Pcm24PackedLe => {
                        let v = (s * 8_388_608.0).round() as i32;
                        out_bytes.extend_from_slice(&v.to_le_bytes()[..3]);
                    }
                    AudioSampleEncoding::Pcm16Le => {
                        let v = (s * 32_768.0).round() as i16;
                        out_bytes.extend_from_slice(&v.to_le_bytes());
                    }
                    AudioSampleEncoding::PcmFloatLe => {
                        out_bytes.extend_from_slice(&(s as f32).to_le_bytes());
                    }
                }
            }
        }
        let chunk_boottime_ns =
            self.origin_boottime_ns + ((self.frame_cursor as i64) * 1_000_000_000 / i64::from(self.sample_rate_hz));
        self.frame_cursor += frames as u64;
        self.chunks_read.fetch_add(1, Ordering::SeqCst);
        Ok(AudioReadStatus {
            frames_read: frames as u32,
            bytes_read: total_bytes,
            timestamp_boottime_ns: chunk_boottime_ns,
            timestamp_available: true,
        })
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        self.route.coexistence
    }
}

impl AudioCaptureService for FakeAudioCaptureService {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        self.open_calls.fetch_add(1, Ordering::SeqCst);
        self.opened_specs.lock().unwrap().push(*spec);
        let (actual_source, fell_back, bt_warn, dev_name) = match spec.source {
            AudioInputSource::UsbC if !self.usb_connected => {
                (AudioInputSource::BuiltIn, true, false, Some("Built-in Mic".to_owned()))
            }
            AudioInputSource::Bluetooth if !self.bluetooth_connected => {
                (AudioInputSource::BuiltIn, true, false, Some("Built-in Mic".to_owned()))
            }
            AudioInputSource::Bluetooth => (AudioInputSource::Bluetooth, false, true, Some("BT Headset".to_owned())),
            other => (other, false, false, Some("Mic".to_owned())),
        };
        let actual_backend = match spec.backend {
            shell_contract::audio_capture::AudioCaptureBackendKind::OwnUnprocessed => {
                AudioActualBackend::AAudioUnprocessed
            }
            shell_contract::audio_capture::AudioCaptureBackendKind::VendorCamcorder => {
                AudioActualBackend::AudioRecordCamcorder
            }
        };
        let encoding = if matches!(
            spec.backend,
            shell_contract::audio_capture::AudioCaptureBackendKind::OwnUnprocessed
        ) && spec.prefer_24bit
        {
            AudioSampleEncoding::Pcm24PackedLe
        } else {
            AudioSampleEncoding::Pcm16Le
        };
        Ok(Box::new(FakeAudioStream {
            route: AudioRouteInfo {
                requested_source: spec.source,
                actual_source,
                actual_backend,
                device_id: if fell_back { 20 } else { 15 },
                device_name: dev_name,
                fell_back_to_built_in: fell_back,
                bluetooth_hfp_warning: bt_warn,
                coexistence: AudioPlaybackCoexistenceState {
                    a2dp_music_active: self.a2dp_music_active && !bt_warn,
                    bluetooth_sco_on: bt_warn,
                    audio_mode: 0,
                },
            },
            encoding,
            sample_rate_hz: spec.sample_rate_hz,
            channel_count: spec.channel_count,
            frame_cursor: 0,
            origin_boottime_ns: self.origin_boottime_ns,
            tone_hz: self.tone_hz,
            chunks_read: Arc::clone(&self.chunks_read),
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState {
            a2dp_music_active: self.a2dp_music_active,
            bluetooth_sco_on: false,
            audio_mode: 0,
        }
    }
}
