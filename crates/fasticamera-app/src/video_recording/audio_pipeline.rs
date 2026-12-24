//! Фоновый рабочий поток аудиозахвата и DSP `audio-engine` для `.mp4` (AAC) и `.mov` (LPCM).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use crate::stepped_poll::StepPoll;
use audio_engine::{AtomicAudioLevelMeter, AudioClockPolicy, AudioDspConfig, AudioDspProcessor, PcmSampleFormat};
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureBackendKind, AudioCaptureError, AudioCaptureService, AudioCaptureSpec,
    AudioInputSource, AudioPlaybackCoexistenceState, AudioRouteInfo,
};
use shell_contract::turns;
use shell_contract::video_recorder::AudioPcmQueue;
use video_contract::{
    AudioDspSettings, AudioGainDb, AudioLevelSnapshot, AudioLimiterToggle, AudioPipelineMode, AudioRecordingConfig,
    AudioRouteStatus, AudioSourceKind, WindFilterHpf,
};

const AUDIO_BLOCK_FRAMES_CAP: usize = 8192;

/// Приёмник уже обработанного `audio-engine` PCM-потока.
pub enum AudioProcessedSink {
    /// Очередь кодера AAC-LC в `.mp4` (`PCM 16-bit LE`).
    AacPcmQueue(Arc<dyn AudioPcmQueue>),
    /// Канал несжатых LPCM-чанков в поток муксера `.mov` (`PCM 16-bit` или `24-bit LE`).
    MovLpcmChannel(SyncSender<MovAudioChunk>),
}

/// Обработанный чанк LPCM для [`QuickTimeMovMuxer`].
#[derive(Debug, Clone)]
pub struct MovAudioChunk {
    pub pts_us: i64,
    pub frames: u32,
    pub pcm_bytes: Vec<u8>,
}

/// Сводка завершённой аудио-сессии (для диагностики и проверок `A1`/`A3`/`VD13`/`VA5`).
#[derive(Debug, Clone)]
pub struct AudioPipelineSummary {
    pub route: AudioRouteInfo,
    pub actual_backend: AudioActualBackend,
    pub coexistence_before: AudioPlaybackCoexistenceState,
    pub coexistence_during: AudioPlaybackCoexistenceState,
    pub coexistence_after: AudioPlaybackCoexistenceState,
    pub final_levels: AudioLevelSnapshot,
    pub chunks_written: u64,
    pub frames_written: u64,
    pub timestamps_available: u64,
    pub timestamps_unavailable: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
struct PendingDspControls {
    gain: Option<AudioGainDb>,
    wind_hpf: Option<WindFilterHpf>,
    limiter: Option<AudioLimiterToggle>,
}

struct SharedState {
    paused: AtomicBool,
    total_paused_offset_ns: AtomicI64,
    stop: AtomicBool,
    chunks_written: AtomicU64,
    frames_written: AtomicU64,
    ts_available: AtomicU64,
    ts_unavailable: AtomicU64,
    meter: Arc<AtomicAudioLevelMeter>,
    pending_dsp: Mutex<PendingDspControls>,
    coexistence_during: Mutex<Option<AudioPlaybackCoexistenceState>>,
    error: Mutex<Option<String>>,
}

/// Лёгкая клонируемая ручка живого управления параметрами `audio-engine` и чтения `VA5` уровней.
#[derive(Clone)]
pub struct AudioLiveControl {
    shared: Arc<SharedState>,
}

impl AudioLiveControl {
    pub fn level_snapshot(&self) -> AudioLevelSnapshot {
        self.shared.meter.snapshot()
    }

    pub fn update_dsp_live(&self, gain: AudioGainDb, wind_hpf: WindFilterHpf, limiter: AudioLimiterToggle) {
        let mut guard = self.shared.pending_dsp.lock().unwrap_or_else(PoisonError::into_inner);
        guard.gain = Some(gain);
        guard.wind_hpf = Some(wind_hpf);
        guard.limiter = Some(limiter);
    }
}

/// Поправки метки звука на задержку микрофонного тракта, нс.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioClockOffsets {
    /// Сырой микрофон (`AAudio UNPROCESSED`).
    pub own_dsp_ns: i64,
    /// Тракт с обработкой производителя (`AudioRecord CAMCORDER`): шумодав и АРУ Qualcomm задерживают звук.
    pub vendor_ns: i64,
}

impl AudioClockOffsets {
    /// Поправка открытого потока. Задержку даёт тракт, через который звук прошёл НА САМОМ ДЕЛЕ, а не тот, что просили:
    /// микрофон сцены на ПК на просьбу об обработке производителя отдаёт сырой звук, и вычитать из его меток чужую
    /// задержку значило бы сдвинуть звук вперёд картинки на 82 мс (`sim-12`).
    pub fn for_stream(self, pipeline: AudioPipelineMode, actual_backend: AudioActualBackend) -> i64 {
        match (pipeline, actual_backend) {
            (AudioPipelineMode::OwnDsp, _) | (AudioPipelineMode::Vendor, AudioActualBackend::AAudioUnprocessed) => {
                self.own_dsp_ns
            }
            (AudioPipelineMode::Vendor, _) => self.vendor_ns,
        }
    }
}

/// Управляет фоновым потоком `fasticamera-audio` во время записи видео.
pub struct AudioPipelineHandle {
    route: AudioRouteInfo,
    coexistence_before: AudioPlaybackCoexistenceState,
    service: Arc<dyn AudioCaptureService>,
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
    aac_queue: Option<Arc<dyn AudioPcmQueue>>,
}

impl AudioPipelineHandle {
    /// Открывает системный микрофон, строит [`AudioDspProcessor`] и запускает поток захвата.
    pub fn start(
        service: Arc<dyn AudioCaptureService>,
        config: AudioRecordingConfig,
        output_format: PcmSampleFormat,
        clock_offsets: AudioClockOffsets,
        initial_mute_ms: u32,
        sink: AudioProcessedSink,
    ) -> Result<Self, String> {
        let coexistence_before = service.query_coexistence();
        let spec = AudioCaptureSpec {
            backend: match config.pipeline {
                AudioPipelineMode::OwnDsp => AudioCaptureBackendKind::OwnUnprocessed,
                AudioPipelineMode::Vendor => AudioCaptureBackendKind::VendorCamcorder,
            },
            source: source_to_shell(config.source),
            sample_rate_hz: 48_000,
            channel_count: config.dsp.channels.channel_count(),
            prefer_24bit: matches!(config.pipeline, AudioPipelineMode::OwnDsp)
                && matches!(output_format, PcmSampleFormat::I24PackedLe),
        };

        let stream = service.open_stream(&spec).map_err(|err| match err {
            AudioCaptureError::PermissionDenied => "нет разрешения RECORD_AUDIO".to_owned(),
            other => other.to_string(),
        })?;

        let route = stream.route_info().clone();
        let in_format = PcmSampleFormat::from(stream.encoding());
        let sample_rate_hz = stream.sample_rate_hz();
        let input_channels = stream.channel_count();

        let processor = AudioDspProcessor::new(AudioDspConfig {
            sample_rate_hz,
            input_channels,
            pipeline: config.pipeline,
            dsp: AudioDspSettings {
                gain_db: config.dsp.gain_db,
                limiter: config.dsp.limiter,
                wind_hpf: config.dsp.wind_hpf,
                channels: config.dsp.channels,
            },
            input_format: in_format,
            output_format,
            clock_policy: AudioClockPolicy::new(clock_offsets.for_stream(config.pipeline, route.actual_backend)),
            initial_mute_ms,
            max_frames_per_chunk: AUDIO_BLOCK_FRAMES_CAP,
        })
        .map_err(|err| err.to_string())?;

        let meter = Arc::new(AtomicAudioLevelMeter::new());
        let shared = Arc::new(SharedState {
            paused: AtomicBool::new(false),
            total_paused_offset_ns: AtomicI64::new(0),
            stop: AtomicBool::new(false),
            chunks_written: AtomicU64::new(0),
            frames_written: AtomicU64::new(0),
            ts_available: AtomicU64::new(0),
            ts_unavailable: AtomicU64::new(0),
            meter: Arc::clone(&meter),
            pending_dsp: Mutex::new(PendingDspControls::default()),
            coexistence_during: Mutex::new(None),
            error: Mutex::new(None),
        });
        let aac_queue = match &sink {
            AudioProcessedSink::AacPcmQueue(q) => Some(Arc::clone(q)),
            AudioProcessedSink::MovLpcmChannel(_) => None,
        };

        let shared_w = Arc::clone(&shared);
        // Участник очереди ходов: уровень звука виден на экране, а блоки идут в файл и журнал.
        let worker = turns::spawn(thread::Builder::new().name("fasticamera-audio".to_owned()), move || {
            run_audio_worker(stream, processor, sink, shared_w)
        })
        .map_err(|err| format!("не удалось запустить поток fasticamera-audio: {err}"))?;

        Ok(Self {
            route,
            coexistence_before,
            service,
            shared,
            worker: Some(worker),
            aac_queue,
        })
    }

    pub fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }

    pub fn route_status(&self) -> AudioRouteStatus {
        AudioRouteStatus {
            requested_source: source_from_shell(self.route.requested_source),
            actual_source: source_from_shell(self.route.actual_source),
            fell_back_to_built_in: self.route.fell_back_to_built_in,
            bluetooth_hfp_warning: self.route.bluetooth_hfp_warning,
            device_name: self.route.device_name.clone(),
        }
    }

    pub fn level_meter(&self) -> Arc<AtomicAudioLevelMeter> {
        Arc::clone(&self.shared.meter)
    }

    pub fn live_control(&self) -> AudioLiveControl {
        AudioLiveControl {
            shared: Arc::clone(&self.shared),
        }
    }

    pub fn set_paused(&self, paused: bool, total_paused_offset_ns: i64) {
        self.shared
            .total_paused_offset_ns
            .store(total_paused_offset_ns, Ordering::Release);
        self.shared.paused.store(paused, Ordering::Release);
    }

    pub fn update_dsp_live(&self, gain: AudioGainDb, wind_hpf: WindFilterHpf, limiter: AudioLimiterToggle) {
        let mut guard = self.shared.pending_dsp.lock().unwrap_or_else(PoisonError::into_inner);
        guard.gain = Some(gain);
        guard.wind_hpf = Some(wind_hpf);
        guard.limiter = Some(limiter);
    }

    pub fn poll_error(&self) -> Option<String> {
        self.shared.error.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Останавливает захват, дожидается завершения потока и подаёт EOS в AAC-кодер.
    pub fn stop_and_join(mut self) -> AudioPipelineSummary {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> AudioPipelineSummary {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = turns::join(worker);
        }
        if let Some(q) = self.aac_queue.take() {
            q.signal_eos();
        }
        let coexistence_after = self.service.query_coexistence();
        let coexistence_during = self
            .shared
            .coexistence_during
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(self.coexistence_before);

        AudioPipelineSummary {
            actual_backend: self.route.actual_backend,
            route: self.route.clone(),
            coexistence_before: self.coexistence_before,
            coexistence_during,
            coexistence_after,
            final_levels: self.shared.meter.snapshot(),
            chunks_written: self.shared.chunks_written.load(Ordering::Acquire),
            frames_written: self.shared.frames_written.load(Ordering::Acquire),
            timestamps_available: self.shared.ts_available.load(Ordering::Acquire),
            timestamps_unavailable: self.shared.ts_unavailable.load(Ordering::Acquire),
            error: self.shared.error.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        }
    }
}

impl Drop for AudioPipelineHandle {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.stop_inner();
        }
    }
}

/// Пауза пустого круга после роспуска очереди ходов (в живом режиме ждёт сам микрофон).
const EMPTY_READ_PAUSE: std::time::Duration = std::time::Duration::from_millis(4);

fn run_audio_worker(
    mut stream: Box<dyn shell_contract::audio_capture::AudioCaptureStream>,
    mut processor: AudioDspProcessor,
    sink: AudioProcessedSink,
    shared: Arc<SharedState>,
) {
    let out_bps = match processor.output_channel_count() {
        1 => 3,
        _ => 6,
    };
    let mut raw_buf = Vec::with_capacity(8192 * 8);
    let mut out_buf = vec![0_u8; AUDIO_BLOCK_FRAMES_CAP * out_bps];
    let mut read_count = 0_u64;

    let mut poll = StepPoll::begin();
    while !shared.stop.load(Ordering::Acquire) {
        // Пустой блок (микрофон ещё не набрал) в пошаговом режиме отдаёт ход: часы двигает только водитель.
        poll.next_round(EMPTY_READ_PAUSE);
        let status = match stream.read_chunk(&mut raw_buf) {
            Ok(s) => s,
            Err(err) => {
                *shared.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(err.to_string());
                break;
            }
        };
        if status.frames_read == 0 || status.bytes_read == 0 {
            continue;
        }
        poll.note_progress();
        if status.timestamp_available {
            shared.ts_available.fetch_add(1, Ordering::Relaxed);
        } else {
            shared.ts_unavailable.fetch_add(1, Ordering::Relaxed);
        }

        read_count += 1;
        if read_count == 1 || read_count.is_multiple_of(32) {
            let coex = stream.query_coexistence();
            *shared.coexistence_during.lock().unwrap_or_else(PoisonError::into_inner) = Some(coex);
        }

        // На паузе продолжаем вычитывать буфер микрофона, но не отдаём PCM в кодер/муксер.
        if shared.paused.load(Ordering::Acquire) {
            continue;
        }

        {
            let mut pending = shared.pending_dsp.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(gain) = pending.gain.take() {
                processor.set_gain_db(gain);
            }
            if let Some(hpf) = pending.wind_hpf.take() {
                processor.set_wind_hpf(hpf);
            }
            if let Some(lim) = pending.limiter.take() {
                processor.set_limiter(lim);
            }
        }

        let paused_offset_ns = shared.total_paused_offset_ns.load(Ordering::Acquire);
        let processed = processor.process_chunk(
            &raw_buf[..status.bytes_read],
            status.timestamp_boottime_ns,
            paused_offset_ns,
            &mut out_buf,
            Some(&shared.meter),
        );
        if processed.frames == 0 || processed.bytes_written == 0 {
            continue;
        }

        match &sink {
            AudioProcessedSink::AacPcmQueue(queue) => {
                if let Err(err) = queue.queue_pcm(&out_buf[..processed.bytes_written], processed.pts_us) {
                    *shared.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(err.to_string());
                    break;
                }
            }
            AudioProcessedSink::MovLpcmChannel(tx) => {
                let chunk = MovAudioChunk {
                    pts_us: processed.pts_us,
                    frames: processed.frames as u32,
                    pcm_bytes: out_buf[..processed.bytes_written].to_vec(),
                };
                if tx.send(chunk).is_err() {
                    break;
                }
            }
        }
        shared.chunks_written.fetch_add(1, Ordering::Relaxed);
        shared
            .frames_written
            .fetch_add(processed.frames as u64, Ordering::Relaxed);
    }
}

pub(super) fn source_to_shell(source: AudioSourceKind) -> AudioInputSource {
    match source {
        AudioSourceKind::Auto => AudioInputSource::Auto,
        AudioSourceKind::BuiltIn => AudioInputSource::BuiltIn,
        AudioSourceKind::UsbC => AudioInputSource::UsbC,
        AudioSourceKind::Bluetooth => AudioInputSource::Bluetooth,
    }
}

pub(super) fn source_from_shell(source: AudioInputSource) -> AudioSourceKind {
    match source {
        AudioInputSource::Auto => AudioSourceKind::Auto,
        AudioInputSource::BuiltIn => AudioSourceKind::BuiltIn,
        AudioInputSource::UsbC => AudioSourceKind::UsbC,
        AudioInputSource::Bluetooth => AudioSourceKind::Bluetooth,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Поправка следует за трактом, который звук прошёл: на телефоне режим производителя всегда открывает
    /// `AudioRecord`, сырой микрофон в ответ на ту же просьбу его задержки не имеет.
    #[test]
    fn the_clock_offset_follows_the_path_the_sound_really_took() {
        let offsets = AudioClockOffsets {
            own_dsp_ns: 5,
            vendor_ns: -82,
        };
        let vendor = AudioPipelineMode::Vendor;
        for on_the_phone in [
            AudioActualBackend::AudioRecordCamcorder,
            AudioActualBackend::AudioRecordMic,
            AudioActualBackend::AudioRecordUnprocessed,
            AudioActualBackend::AudioRecordVoiceRecognition,
        ] {
            assert_eq!(offsets.for_stream(vendor, on_the_phone), -82, "{on_the_phone:?}");
        }
        assert_eq!(offsets.for_stream(vendor, AudioActualBackend::AAudioUnprocessed), 5);
        assert_eq!(
            offsets.for_stream(AudioPipelineMode::OwnDsp, AudioActualBackend::AudioRecordUnprocessed),
            5
        );
    }
}
