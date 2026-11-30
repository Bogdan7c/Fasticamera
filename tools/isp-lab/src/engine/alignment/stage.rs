//! Вид «Совмещение» для `frame_job`: трекер (CPU) и картинка (GPU) за одним входом.
//!
//! # Ленивый спрос
//! Кадр зовёт [`AlignmentStage::prepare_frame`] только когда сравнение показывает вид «Совмещение». Пока он не
//! показан, не открывается второй читатель серии, не строятся пирамиды и не выделяется память GPU — другие виды
//! этой работы не оплачивают. Память трекера (прошлый кадр) при этом не обновляется: вид, включённый посреди
//! проигрывания, начнёт с «прошлый кадр прочитан с диска».

use std::path::Path;

use ash::vk;
use camera_motion::StreamEpoch;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};
use raw_series::manifest::SeriesManifest;

use super::setup::{LoadedMotionProfile, SeriesMotion};
use super::side_reader::SideReader;
use super::tracker::{AlignmentTracker, CurrentFrame};
use crate::engine::alignment_api::{AfterSeek, AlignmentDisplay, AlignmentReport};
use crate::frame_params::ShadingPolicy;
use crate::gpu::alignment_view::{AlignmentGpu, AlignmentViewError};
use crate::removed_gain::RemovedGain;

/// Вид «Совмещение» открытой серии (см. модуль).
pub struct AlignmentStage {
    tracker: AlignmentTracker,
    gpu: Option<AlignmentGpu>,
    /// Размер картинки вида: полезная область кадра.
    extent: vk::Extent2D,
}

impl AlignmentStage {
    /// Вид для серии: геометрия камеры из профиля (или причина, почему её нет) и боковой читатель каталога.
    pub fn new(
        directory: &Path,
        profile: &LoadedMotionProfile,
        manifest: &SeriesManifest,
        shading: ShadingPolicy,
        epoch: StreamEpoch,
        extent: vk::Extent2D,
    ) -> Self {
        let motion = SeriesMotion::build(profile, manifest, shading, epoch);
        Self {
            tracker: AlignmentTracker::new(motion, SideReader::new(directory.to_owned()), AfterSeek::default()),
            gpu: None,
            extent,
        }
    }

    /// Считает совмещение кадра и кладёт плоскости на GPU, если результат новый.
    pub fn prepare_frame(&mut self, context: &GpuContext, frame: &CurrentFrame<'_>) -> Result<(), AlignmentViewError> {
        let result = self.tracker.analyze(frame);
        let gpu = match self.gpu.take() {
            Some(gpu) => gpu,
            None => AlignmentGpu::new(context)?,
        };
        let gpu = self.gpu.insert(gpu);
        match &result.planes {
            Some(planes) => {
                if gpu.uploaded_generation() != Some(result.generation) {
                    gpu.upload(result.generation, planes)?;
                }
            }
            None => gpu.show_neutral(),
        }
        Ok(())
    }

    /// Записывает картинку варианта (после [`Self::prepare_frame`] этого или прошлого кадра).
    pub fn record(
        &mut self,
        display: AlignmentDisplay,
        command_buffer: vk::CommandBuffer,
        gain: RemovedGain,
    ) -> Result<(), AlignmentViewError> {
        let extent = self.extent;
        let gpu = self.gpu.as_mut().ok_or(AlignmentViewError::NoPicture)?;
        gpu.record(display, extent, command_buffer, gain)
    }

    /// Fence кадра сигнален.
    pub fn release_after_fence(&self) -> Result<(), AlignmentViewError> {
        match &self.gpu {
            Some(gpu) => gpu.release_after_fence(),
            None => Ok(()),
        }
    }

    /// Картинка варианта для сборки окна.
    pub fn picture(
        &self,
        display: AlignmentDisplay,
    ) -> Result<(&StorageImage, StorageImagePreviousUse), AlignmentViewError> {
        self.gpu.as_ref().ok_or(AlignmentViewError::NoPicture)?.picture(display)
    }

    /// Последний отчёт для окна.
    pub fn report(&self) -> Option<&AlignmentReport> {
        self.tracker.latest().map(|result| &result.report)
    }

    /// GPU-часть вида (для тестов памяти).
    #[cfg(test)]
    pub fn gpu(&self) -> Option<&AlignmentGpu> {
        self.gpu.as_ref()
    }

    /// Трекер (для тестов правила памяти).
    #[cfg(test)]
    pub fn tracker(&self) -> &AlignmentTracker {
        &self.tracker
    }

    /// Бросает память прошлого кадра и ответ (сброс памяти пользователем).
    pub fn forget(&mut self) {
        self.tracker.forget();
    }

    /// Спрос на вид пропал (сравнение его не показывает): отпускает всю память вида — пирамиду прошлого кадра,
    /// плоскости, буферы GPU и второй читатель серии. Вернувшись к виду, прошлый кадр прочитается с диска, как после
    /// перемотки. Звать, когда GPU простаивает (между кадрами: стенд ждёт каждый кадр).
    pub fn release_memory(&mut self) {
        if self.holds_memory() {
            self.tracker.release_memory();
            self.gpu = None;
        }
    }

    /// Держит ли вид память (для тестов и решений о сбросе).
    pub fn holds_memory(&self) -> bool {
        self.gpu.is_some() || self.tracker.holds_memory()
    }

    /// Возвращает GPU-часть после сбоя (`discard_gpu`) без нового расчёта: плоскости последнего ответа грузятся заново.
    /// Нужна пересборке картинки без нового кадра, которая не зовёт [`Self::prepare_frame`].
    pub fn restore_gpu(&mut self, context: &GpuContext) -> Result<(), AlignmentViewError> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let mut gpu = AlignmentGpu::new(context)?;
        match self.tracker.latest() {
            Some(result) => match &result.planes {
                Some(planes) => gpu.upload(result.generation, planes)?,
                None => gpu.show_neutral(),
            },
            None => gpu.show_neutral(),
        }
        self.gpu = Some(gpu);
        Ok(())
    }

    /// Бросает ресурсы GPU (после сбоя кадра их состояние неизвестно). Ответ трекера остаётся: следующий кадр
    /// загрузит плоскости заново, потому что `uploaded_generation` новой картинки пуст. Звать, когда GPU простаивает.
    pub fn discard_gpu(&mut self) {
        self.gpu = None;
    }
}
