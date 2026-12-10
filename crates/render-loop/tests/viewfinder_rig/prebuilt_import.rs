//! Импорт кадров стенда без работы на GPU: одна готовая картинка на весь прогон (см. [`ImportCost`]).

use std::collections::HashMap;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use raw_frame_stream::RawFrameLease;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial};

use super::{CellValues, FRAME_SIZE, bggr_sample};

/// Как импортёр стенда готовит картинку кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportCost {
    /// Своя картинка на каждый кадр: загрузка блокирующей разовой командой GPU (так делали все старые тесты).
    OneShotPerFrame,
    /// Одна картинка на весь прогон, собранная при создании: импорт кадра не трогает GPU (как импорт буфера
    /// камеры на телефоне). Нужна тестам, где GPU намеренно «занят»: блокирующий импорт встал бы вместе с ним.
    PrebuiltOnce,
}

/// Импортёр с одной готовой картинкой для всех кадров (сюжет один): импорт не отправляет работу на GPU.
pub struct PrebuiltImporter {
    image: SyntheticRaw16,
    counters: ImportCacheCounters,
}

impl CameraFrameImporter for PrebuiltImporter {
    fn import_frame(
        &mut self,
        _lease: &RawFrameLease,
        _submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        self.counters.hits += 1;
        Ok(self.image.source())
    }

    fn retire_completed(&mut self, _completed: SubmissionSerial) {}

    fn release_all_imports_gpu_idle(&mut self) {}

    fn imports_alive(&self) -> usize {
        1
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

/// Импортёр с одной картинкой по первому сюжету стенда (для тестов, где GPU намеренно занят).
pub fn importer_for(
    context: &GpuContext,
    cells: &HashMap<i64, CellValues>,
) -> Result<Box<dyn CameraFrameImporter>, CameraImportError> {
    let cell = *cells
        .values()
        .next()
        .ok_or_else(|| CameraImportError::Platform("в сюжете нет кадров".to_owned()))?;
    let texels: Vec<u16> = (0..FRAME_SIZE.height)
        .flat_map(|y| (0..FRAME_SIZE.width).map(move |x| bggr_sample(cell, x, y)))
        .collect();
    Ok(Box::new(PrebuiltImporter {
        image: SyntheticRaw16::new(context, FRAME_SIZE.width, FRAME_SIZE.height, &texels)?,
        counters: ImportCacheCounters::default(),
    }))
}
