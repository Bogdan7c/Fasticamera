//! Кадры-эталоны сцены (FR124): склейка потока рендера (кто снимает) с рекордером сцены (кто пишет).
//!
//! Рендер не знает про сцену, рекордер — про видеокарту: здесь перевод типов одной стороны в типы другой и
//! владение заявкой на эталоны на время сцены.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use raw_series::reference::{
    ReferenceFrameInfo, ReferenceGamut, ReferenceKey, ReferencePixelFormat, ReferenceSkipReason, ReferenceTransfer,
};
use raw_series_recorder::{ReferenceFramesConfig, ReferenceInput, ReferencePixelSource};
use render_loop::reference_frames as render;

const LOG_TARGET: &str = "fasticamera::scene_recording";

/// Описание эталона сцены из описания снятой картинки. Им же пользуется инструмент на ПК, складывая кадры
/// прогона: раскладка и подписи цвета у двух сторон одни.
pub fn reference_frame_info(image: &render::ReferenceImage) -> ReferenceFrameInfo {
    ReferenceFrameInfo {
        key: reference_key(image.key),
        width: image.width,
        height: image.height,
        format: match image.format {
            render::ReferencePixelFormat::A2b10g10r10Unorm => ReferencePixelFormat::A2b10g10r10Unorm,
            render::ReferencePixelFormat::Rgba16Float => ReferencePixelFormat::Rgba16Float,
        },
        gamut: match image.color.gamut {
            render::ReferenceGamut::Srgb => ReferenceGamut::Srgb,
            render::ReferenceGamut::DisplayP3 => ReferenceGamut::DisplayP3,
            render::ReferenceGamut::Bt2020 => ReferenceGamut::Bt2020,
            render::ReferenceGamut::AcesAp1 => ReferenceGamut::AcesAp1,
        },
        transfer: match image.color.transfer {
            render::ReferenceTransfer::Sdr => ReferenceTransfer::Sdr,
            render::ReferenceTransfer::Hlg => ReferenceTransfer::Hlg,
            render::ReferenceTransfer::Pq => ReferenceTransfer::Pq,
            render::ReferenceTransfer::LogAcescct => ReferenceTransfer::LogAcescct,
        },
    }
}

/// Ключ кадра сцены из ключа кадра рендера.
pub fn reference_key(key: render::ReferenceKey) -> ReferenceKey {
    ReferenceKey {
        sequence: key.sequence,
        sensor_ns: key.sensor_ns,
    }
}

/// Приёмник эталонов телефона: всё сразу уходит в дорожку рекордера (поток рендера не ждёт).
struct RecorderReferenceSink {
    input: ReferenceInput,
    /// Копии, записанные на видеокарте и ещё не выданные: конец сцены называет их пропущенными.
    flight: Mutex<CopiesInFlight>,
}

/// Учёт летящих копий. Отправка в дорожку идёт под этим же замком: выдача с потока рендера и конец сцены с потока
/// сервиса не могут оба записать один ключ.
#[derive(Default)]
struct CopiesInFlight {
    keys: Vec<render::ReferenceKey>,
    /// Срок настал на скрытом экраном кадре и ещё не обслужен ни копией, ни пропуском.
    waiting: Option<render::ReferenceKey>,
    scene_ended: bool,
}

impl RecorderReferenceSink {
    fn new(input: ReferenceInput) -> Self {
        Self {
            input,
            flight: Mutex::default(),
        }
    }

    fn flight(&self) -> MutexGuard<'_, CopiesInFlight> {
        // Под замком только отправка в канал и правка списка: отравленный замок оставляет список целым.
        self.flight.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record_skip(&self, key: render::ReferenceKey, reason: ReferenceSkipReason) {
        if self.input.skipped(reference_key(key), reason).is_err() {
            tracing::debug!(target: LOG_TARGET, sequence = key.sequence, "пропуск эталона после конца сцены");
        }
    }

    /// Сцена кончается: всё, что ещё летит, в неё уже не попадёт — названо пропуском; поздняя выдача игнорируется.
    fn end_scene(&self) {
        let mut flight = self.flight();
        flight.scene_ended = true;
        for key in std::mem::take(&mut flight.keys) {
            self.record_skip(key, ReferenceSkipReason::SceneEnded);
        }
        if let Some(key) = flight.waiting.take() {
            self.record_skip(key, ReferenceSkipReason::NoPicture);
        }
    }
}

/// Пиксели рендера как источник для рекордера.
struct RenderPixels(render::ReferencePixels);

impl ReferencePixelSource for RenderPixels {
    fn read(&self) -> Result<Vec<u8>, String> {
        self.0.read().map_err(|error| error.to_string())
    }
}

impl render::ReferenceSink for RecorderReferenceSink {
    fn copy_started(&self, key: render::ReferenceKey) {
        let mut flight = self.flight();
        if flight.scene_ended {
            self.record_skip(key, ReferenceSkipReason::SceneEnded);
        } else {
            flight.waiting = None;
            flight.keys.push(key);
        }
    }

    fn deadline_waiting(&self, key: render::ReferenceKey) {
        let mut flight = self.flight();
        if !flight.scene_ended {
            flight.waiting.get_or_insert(key);
        }
    }

    fn deliver(&self, image: render::ReferenceImage, pixels: render::ReferencePixels) {
        let mut flight = self.flight();
        if flight.scene_ended {
            // Пропуск этого кадра конец сцены уже записал.
            tracing::debug!(target: LOG_TARGET, sequence = image.key.sequence, "эталон пришёл после конца сцены");
            return;
        }
        flight.keys.retain(|key| *key != image.key);
        let offered = self
            .input
            .frame(reference_frame_info(&image), Box::new(RenderPixels(pixels)));
        if offered.is_err() {
            tracing::warn!(target: LOG_TARGET, sequence = image.key.sequence, "дорожка эталонов закрыта раньше заявки");
        }
    }

    fn skipped(&self, key: render::ReferenceKey, reason: render::ReferenceSkip) {
        let recorded = match reason {
            render::ReferenceSkip::BuffersBusy => ReferenceSkipReason::BuffersBusy,
            render::ReferenceSkip::CopyFailed { message } => {
                tracing::warn!(target: LOG_TARGET, %message, "копия эталона не записана");
                ReferenceSkipReason::CopyFailed
            }
            render::ReferenceSkip::NoPicture => ReferenceSkipReason::NoPicture,
        };
        let mut flight = self.flight();
        flight.waiting = None;
        flight.keys.retain(|flying| *flying != key);
        self.record_skip(key, recorded);
    }
}

/// Открытая на время сцены заявка на эталоны; уничтожение закрывает её.
pub(super) struct ReferenceGuard {
    exchange: render::SharedReferenceExchange,
    sink: Arc<RecorderReferenceSink>,
}

impl ReferenceGuard {
    /// Открывает заявку телефона: эталон на первом кадре не раньше каждого срока от границы сцены.
    pub(super) fn open(
        exchange: render::SharedReferenceExchange,
        config: ReferenceFramesConfig,
        input: ReferenceInput,
    ) -> Self {
        let sink = Arc::new(RecorderReferenceSink::new(input));
        exchange.open(render::ReferenceRequest {
            selection: render::ReferenceSelection::EveryPeriodFromSceneStart {
                period: Duration::from_millis(u64::from(config.period_ms)),
            },
            buffers: config.buffers,
            sink: Arc::clone(&sink) as _,
        });
        Self { exchange, sink }
    }
}

impl Drop for ReferenceGuard {
    fn drop(&mut self) {
        self.exchange.close();
        self.sink.end_scene();
    }
}
