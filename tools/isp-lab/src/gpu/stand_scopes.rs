//! Приборы стенда (план `denoise`, сессия 03, DN28): гистограмма и waveform по выходу стороны — тем же кодом, что
//! в продукте.
//!
//! # Что здесь
//! Стенд не пишет своей математики приборов: [`StandScopes`] держит два `isp_vulkan::scopes::ColorScopes` (по одному
//! на прибор: у `ColorScopes` одна картинка) и правила `scope_model::ResolvedScope`, решённые с настройками
//! продукта ([`ScopeModelSettings::default`]: в поставляемых конфигах продукта секции `viewfinder.scopes.model` нет,
//! значит работает умолчание). Нулевое чтение 12 Мп: приборы читают картинку стороны на GPU, на CPU уходят только
//! маленькие картинки приборов.
//!
//! # Порядок кадра
//! запись приборов в том же командном буфере, что и сторона (картинка стороны уже отдана на чтение в compute) →
//! ожидание кадра → [`StandScopes::release_after_fence`] → [`StandScopes::read_pictures`].
//!
//! # Охват экрана
//! Правила решаются с охватом `DisplayGamut::Srgb`: так продукт решает правила на обычном экране (OKLab-вектороскоп
//! стенд не показывает, поэтому охват влияет только на параметры, которые у гистограммы и waveform от него не
//! зависят).

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};
use isp_model::image::DisplayGamut;
use isp_vulkan::scopes::{ColorScopes, ColorScopesConfig, ScopeError, ScopeFrame, ScopeInput};
use scope_contract::{
    CieDiagram, HistogramMode, ScopeImageSize, ScopeImageSizeError, ScopeKind, ScopeRequest, ScopeScan,
    VectorscopeAxes, VectorscopeZoom,
};
use scope_model::{ResolveError, ResolvedScope, ScopeCounters, ScopeModelSettings};

use crate::engine::api::Picture;
use crate::view::PixelExtent;

/// Ширина картинки каждого прибора, пикселей: два прибора рядом в нижней панели окна.
pub const SCOPE_PICTURE_WIDTH: u32 = 512;
/// Высота картинки каждого прибора, пикселей.
pub const SCOPE_PICTURE_HEIGHT: u32 = 192;
/// Набор дескрипторов приборов (кадр в полёте один).
const FRAME_SLOT: usize = 0;

/// Ошибка приборов стенда.
#[derive(Debug, thiserror::Error)]
pub enum StandScopesError {
    /// Прибор продукта отказал.
    #[error("приборы: {0}")]
    Scope(#[from] ScopeError),
    /// Правило прибора не решилось.
    #[error("приборы: правило: {0}")]
    Resolve(#[from] ResolveError),
    /// Размер картинки прибора недопустим.
    #[error("приборы: размер картинки: {0}")]
    Size(#[from] ScopeImageSizeError),
    /// Картинка стороны не отдана на чтение в compute: меряться нечем.
    #[error("приборы: картинка стороны не отдана на чтение в compute (последнее использование {0:?})")]
    SourceNotReadable(StorageImagePreviousUse),
    /// Приборы ещё не записывали кадр.
    #[error("приборы: кадр ещё не записан")]
    NothingRecorded,
}

/// Один прибор: объекты GPU продукта и его правило.
struct Instrument {
    request: ScopeRequest,
    rule: ResolvedScope,
    scopes: ColorScopes,
}

impl Instrument {
    fn new(
        context: &GpuContext,
        kind: ScopeKind,
        settings: &ScopeModelSettings,
        size: ScopeImageSize,
    ) -> Result<Self, StandScopesError> {
        let request = ScopeRequest {
            kind,
            vectorscope_axes: VectorscopeAxes::YCbCrBt709,
            vectorscope_zoom: VectorscopeZoom::default(),
            histogram_mode: HistogramMode::Rgb,
            cie_diagram: CieDiagram::default(),
            scan: ScopeScan::Upright,
            image_size: size,
        };
        let rule = ResolvedScope::resolve(&request, settings, DisplayGamut::Srgb)?;
        let mut scopes = ColorScopes::new(
            context,
            &ColorScopesConfig {
                frame_slots: 1,
                counter_sizing: settings.clone(),
            },
        )?;
        // Картинка готовится ДО кадра: запись объектов GPU не создаёт.
        scopes.prepare_picture(size)?;
        Ok(Self { request, rule, scopes })
    }
}

/// Какой прибор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instrumentation {
    /// Гистограмма RGB.
    Histogram,
    /// RGB waveform.
    Waveform,
}

/// Картинки приборов, прочитанные на CPU (RGBA8, прямая альфа).
#[derive(Debug, Clone, PartialEq)]
pub struct ScopePictures {
    /// Гистограмма.
    pub histogram: Picture,
    /// Waveform.
    pub waveform: Picture,
}

/// Приборы стенда (см. модуль).
pub struct StandScopes {
    settings: ScopeModelSettings,
    histogram: Instrument,
    waveform: Instrument,
    recorded: bool,
}

impl StandScopes {
    /// Создаёт оба прибора с настройками продукта по умолчанию.
    pub fn new(context: &GpuContext) -> Result<Self, StandScopesError> {
        Self::with_settings(context, ScopeModelSettings::default())
    }

    /// Создаёт приборы с заданными настройками модели (тесты проверяют и нестандартные).
    pub fn with_settings(context: &GpuContext, settings: ScopeModelSettings) -> Result<Self, StandScopesError> {
        let size = ScopeImageSize::try_new(SCOPE_PICTURE_WIDTH, SCOPE_PICTURE_HEIGHT)?;
        Ok(Self {
            histogram: Instrument::new(context, ScopeKind::Histogram, &settings, size)?,
            waveform: Instrument::new(context, ScopeKind::Waveform, &settings, size)?,
            settings,
            recorded: false,
        })
    }

    /// Записывает оба прибора по картинке стороны `image` (её последнее использование — `last_use`) в `command_buffer`.
    /// Картинку приборы только читают.
    pub fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        image: &StorageImage,
        last_use: StorageImagePreviousUse,
    ) -> Result<(), StandScopesError> {
        if last_use != StorageImagePreviousUse::SampledRead(ConsumerStage::Compute) {
            return Err(StandScopesError::SourceNotReadable(last_use));
        }
        let input = ScopeInput {
            view: image.sampled_view(),
            window: SourceWindow::of_content(image.extent()),
        };
        for instrument in [&mut self.histogram, &mut self.waveform] {
            instrument.scopes.record(
                command_buffer,
                &ScopeFrame {
                    input,
                    rule: &instrument.rule,
                    settings: &self.settings,
                    picture_size: instrument.request.image_size,
                    frame_slot: FRAME_SLOT,
                },
            )?;
        }
        self.recorded = true;
        Ok(())
    }

    /// Fence кадра сигнален: наборы дескрипторов приборов снова можно переписывать.
    pub fn release_after_fence(&mut self) -> Result<(), StandScopesError> {
        self.histogram.scopes.release_slot_after_fence(FRAME_SLOT)?;
        self.waveform.scopes.release_slot_after_fence(FRAME_SLOT)?;
        Ok(())
    }

    /// Читает картинки приборов последнего кадра (блокирует до завершения GPU; кадр должен быть дождан).
    pub fn read_pictures(&self, generation: u64) -> Result<ScopePictures, StandScopesError> {
        if !self.recorded {
            return Err(StandScopesError::NothingRecorded);
        }
        Ok(ScopePictures {
            histogram: read_picture(&self.histogram, generation)?,
            waveform: read_picture(&self.waveform, generation)?,
        })
    }

    /// Счётчики прибора последнего кадра — то, что посчитал GPU (сверка с эталоном `scope-model` в тестах).
    pub fn read_counters_blocking(&self, which: Instrumentation) -> Result<ScopeCounters, StandScopesError> {
        Ok(self.instrument(which).scopes.read_back_counters_blocking()?)
    }

    /// Правило прибора (эталону тестов нужны те же шаги отсчётов).
    pub fn rule(&self, which: Instrumentation) -> &ResolvedScope {
        &self.instrument(which).rule
    }

    /// Настройки модели, с которыми решены правила.
    pub fn settings(&self) -> &ScopeModelSettings {
        &self.settings
    }

    fn instrument(&self, which: Instrumentation) -> &Instrument {
        match which {
            Instrumentation::Histogram => &self.histogram,
            Instrumentation::Waveform => &self.waveform,
        }
    }
}

/// Картинка прибора → RGBA8 для окна.
fn read_picture(instrument: &Instrument, generation: u64) -> Result<Picture, StandScopesError> {
    let readback = instrument.scopes.read_back_picture_blocking()?;
    let rgba8 = readback.texels.iter().flat_map(|texel| texel.map(to_byte)).collect();
    Ok(Picture {
        extent: PixelExtent {
            width: readback.size.width(),
            height: readback.size.height(),
        },
        rgba8,
        generation,
    })
}

/// Значение 0…1 → байт (с округлением; вне диапазона зажимается).
fn to_byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_values_round_to_the_nearest_byte_and_clamp() {
        assert_eq!(to_byte(0.0), 0);
        assert_eq!(to_byte(1.0), 255);
        assert_eq!(to_byte(0.5), 128);
        assert_eq!(to_byte(-0.3), 0);
        assert_eq!(to_byte(7.0), 255);
    }
}
