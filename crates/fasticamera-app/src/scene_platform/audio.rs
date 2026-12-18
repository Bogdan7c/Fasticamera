//! Сырой звук микрофона для сцены (E88): тот же путь открытия, что у звука видео (`AudioCaptureService::open_stream`,
//! AAudio UNPROCESSED с откатом на `AudioRecord`), но без обработки приложения и без кодера: блоки идут в рекордер
//! сцены как есть.
//!
//! # Поток чтения
//! Платформенное чтение блокирующее, поэтому у захвата свой поток. Он владеет открытым потоком микрофона и
//! [`AudioSender`] рекордера. Страж [`AudioCapture`] при сбросе просит поток остановиться и ДОЖИДАЕТСЯ его: после
//! закрытия сцены микрофон гарантированно освобождён (иначе следующая запись видео не получила бы микрофон).
//! Пауза записи на звук не действует: в сцену идёт всё, что слышал микрофон.
//!
//! # Что значит «звука нет»
//! Нет разрешения, микрофон занят или сервис не подключён — сцена снимается без звука, и причина попадает в сцену
//! явной пометкой (`Unavailable`): отказом это не считается.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use raw_series::scene::{AudioFormat, AudioTimeSource};
use raw_series_recorder::{AudioBlockInput, AudioSender, SceneClosed};
use shell_contract::audio_capture::{
    AudioCaptureBackendKind, AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream,
    AudioInputSource,
};
use shell_contract::clock::BoottimeNanos;

use crate::scene_recording::{AudioCapture, AudioStartOutcome, SceneAudioSource};

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Параметры открытия сырого звука (из секции `raw_scene` конфига запуска).
#[derive(Debug, Clone, Copy)]
pub struct SceneAudioSettings {
    pub sample_rate_hz: u32,
    pub channel_count: u8,
    pub prefer_24bit: bool,
}

/// Сырой звук сцены поверх платформенного сервиса захвата.
pub struct SceneAudio {
    /// `None` — сервиса захвата в сборке нет (ПК без микрофона).
    service: Option<Arc<dyn AudioCaptureService>>,
    settings: SceneAudioSettings,
}

impl SceneAudio {
    pub fn new(service: Option<Arc<dyn AudioCaptureService>>, settings: SceneAudioSettings) -> Self {
        Self { service, settings }
    }

    fn capture_spec(&self) -> AudioCaptureSpec {
        AudioCaptureSpec {
            // Сырой звук без вендорской обработки: вендорский режим (АРУ, шумодав) физику сцены искажал бы.
            backend: AudioCaptureBackendKind::OwnUnprocessed,
            source: AudioInputSource::Auto,
            sample_rate_hz: self.settings.sample_rate_hz,
            channel_count: self.settings.channel_count,
            prefer_24bit: self.settings.prefer_24bit,
        }
    }
}

impl SceneAudioSource for SceneAudio {
    fn start_capture(&self, mut sender: AudioSender) -> AudioStartOutcome {
        let Some(service) = &self.service else {
            return AudioStartOutcome::Unavailable {
                message: "сервис захвата звука в этой сборке не подключён".to_owned(),
                sender,
            };
        };
        let stream = match service.open_stream(&self.capture_spec()) {
            Ok(stream) => stream,
            Err(error) => {
                let message = match error {
                    AudioCaptureError::PermissionDenied => "нет разрешения RECORD_AUDIO".to_owned(),
                    other => other.to_string(),
                };
                return AudioStartOutcome::Unavailable { message, sender };
            }
        };
        // Объявляем формат по тому, что открылось НА ДЕЛЕ (платформа могла ответить иначе, чем просили).
        if sender.open(format_of(stream.as_ref())).is_err() {
            // Сцена уже закрыта: звук писать некуда, микрофон освобождаем сразу (`stream` падает здесь).
            return AudioStartOutcome::Started(AudioCapture::new(()));
        }
        AudioStartOutcome::Started(AudioCapture::new(AudioReaderGuard::spawn(stream, sender)))
    }
}

/// Формат, в котором микрофон открылся на деле.
fn format_of(stream: &dyn AudioCaptureStream) -> AudioFormat {
    let route = stream.route_info();
    AudioFormat {
        encoding: stream.encoding(),
        sample_rate_hz: stream.sample_rate_hz(),
        channel_count: stream.channel_count(),
        backend: route.actual_backend,
        source: route.actual_source,
    }
}

/// Поток чтения микрофона. Сброс = остановка и ожидание завершения.
struct AudioReaderGuard {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AudioReaderGuard {
    fn spawn(stream: Box<dyn AudioCaptureStream>, sender: AudioSender) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let spawned = thread::Builder::new()
            .name("scene-audio".to_owned())
            .spawn(move || read_until_stopped(stream, sender, &worker_stop));
        let worker = match spawned {
            Ok(handle) => Some(handle),
            Err(error) => {
                // Поток не создан: `stream` и `sender` упали вместе с замыканием, микрофон свободен. Сцена пойдёт без
                // звука; пометки в сцене не будет (отправитель уничтожен), поэтому причина — в лог.
                tracing::error!(target: LOG_TARGET, %error, "поток чтения микрофона сцены не запущен: сцена без звука");
                None
            }
        };
        Self { stop, worker }
    }
}

impl Drop for AudioReaderGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!(target: LOG_TARGET, "поток чтения микрофона сцены завершился паникой");
        }
    }
}

/// Читает блоки микрофона и отдаёт рекордеру, пока не попросят остановиться, не закроется сцена или не сломается чтение.
fn read_until_stopped(mut stream: Box<dyn AudioCaptureStream>, mut sender: AudioSender, stop: &AtomicBool) {
    let mut chunk = Vec::new();
    while !stop.load(Ordering::Acquire) {
        let status = match stream.read_chunk(&mut chunk) {
            Ok(status) => status,
            Err(error) => {
                // Сбой чтения: в звуке встаёт пробел с причиной, дальше блоков не будет.
                let _closed: Result<(), SceneClosed> = sender.capture_failed(error.to_string());
                return;
            }
        };
        if status.frames_read == 0 || status.bytes_read == 0 {
            continue;
        }
        let bytes = chunk[..status.bytes_read.min(chunk.len())].to_vec();
        let block = AudioBlockInput {
            time: BoottimeNanos::from_nanos(status.timestamp_boottime_ns),
            time_source: time_source_of(status.timestamp_available),
            frames: status.frames_read,
            bytes,
        };
        if sender.push_block(block).is_err() {
            // Сцена закрыта: читать больше некому.
            return;
        }
    }
}

/// Платформа назвала время блока (`available`) или оно продолжено по частоте от прошлой отметки.
fn time_source_of(timestamp_available: bool) -> AudioTimeSource {
    if timestamp_available {
        AudioTimeSource::Platform
    } else {
        AudioTimeSource::Extrapolated
    }
}
