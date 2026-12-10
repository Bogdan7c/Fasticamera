//! Хранитель последнего кадра, который показал экран (FixB2 #13).
//!
//! Зачем: у видеоцепочки ОДНА картинка «для показа» (полная или, при прямых шагах с половинным превью, вдвое меньшая;
//! какую именно, решает владелец цепочки), и проход ISP каждого шага перезаписывает её. Пока экран прячет кадры
//! (чёрный, удержание после переворота, холодный баланс белого), в файле на их метках должен лежать размытый
//! заполнитель из последнего ПОКАЗАННОГО кадра. Без копии этот кадр жил бы только до первого скрытого прохода ISP, и
//! остальные скрытые кадры оставляли бы в файле дыру по меткам. Хранитель делает ОДНУ копию выхода перед первым скрытым
//! проходом; все скрытые кадры (и заполнитель переворота) читают её, пока экран не покажет следующий кадр.
//!
//! Копия делается только при входе в скрытый отрезок (редкое событие), а не каждый кадр: память под картинку выделяется
//! лениво при первой копии и живёт до снятия взвода; лишних копий в обычной записи нет.
//!
//! Владение: картинка и её раскладка принадлежат хранителю; компоновщик кодера только читает её на стадии фрагмента.
//! Перезапись безопасна: шаги идут в одну очередь, а копия ждёт прошлых читателей барьером
//! (`SampledRead(Fragment)` → запись копированием).

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{
    SampledImageView, StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};

use crate::vulkan_backend::camera::pipelines::CameraPipelines;

/// Читатель копии: компоновщик кодера (фрагментный шейдер).
const KEEPER_READER: ConsumerStage = ConsumerStage::Fragment;

/// Формат хранимой картинки: тот же, что у выхода цепочки (копия между разными форматами невозможна).
const KEEPER_FORMAT_POLICY: StorageFormatPolicy = StorageFormatPolicy::PreferTenBitUnorm;

/// Состояние до последней копии: если сабмит шага не принят, GPU копию не выполнил.
#[derive(Debug, Clone, Copy)]
struct RetainUndo {
    previous_use: StorageImagePreviousUse,
    window: Option<SourceWindow>,
}

/// Хранитель последнего показанного кадра взведённого пути.
#[derive(Default)]
pub(in crate::vulkan_backend::camera) struct ShownFrameKeeper {
    /// Картинка (`None` — копий ещё не было; выделяется при первой).
    image: Option<StorageImage>,
    /// Как картинку использовали в последний раз (для барьера следующей копии).
    previous_use: Option<StorageImagePreviousUse>,
    /// Окно содержимого скопированного кадра с поворотом цепочки. `Some` — в картинке лежит показанный кадр.
    window: Option<SourceWindow>,
    /// Откат последней копии на случай отказа сабмита.
    undo: Option<RetainUndo>,
}

impl ShownFrameKeeper {
    /// Лежит ли в хранителе показанный кадр (копия сделана и экран не показал более нового).
    pub(in crate::vulkan_backend::camera) fn holds_shown_frame(&self) -> bool {
        self.window.is_some()
    }

    /// Копирует текущую картинку «для показа» цепочки (она ещё содержит показанный кадр: вызывать ДО прохода ISP
    /// скрытого кадра) и запоминает её окно. Размытому заполнителю хватает любого размера картинки показа, поэтому
    /// полный кадр хранителю не нужен и шагу не заказывается. Ошибка копии не меняет прежнее содержимое.
    pub(in crate::vulkan_backend::camera) fn retain_output(
        &mut self,
        context: &GpuContext,
        pipelines: &mut CameraPipelines,
        command_buffer: vk::CommandBuffer,
    ) -> Result<(), GpuError> {
        let (_, window) = pipelines
            .live_shown_frame_source()
            .ok_or_else(|| GpuError::InvalidArgument {
                what: "у видеоцепочки нет показанного выхода: копировать нечего".to_owned(),
            })?;
        let extent = pipelines
            .video_display_extent()
            .ok_or_else(|| GpuError::InvalidArgument {
                what: "единой видеоцепочки нет: хранить нечего".to_owned(),
            })?;
        let image = match self.image.take() {
            Some(image) if image.extent() == extent => image,
            _ => {
                self.previous_use = None;
                StorageImage::new(
                    context,
                    &StorageImageDesc {
                        extent,
                        format_policy: KEEPER_FORMAT_POLICY,
                        usage: StorageImageUsage::ComputeWriteSampledReadTransferDst,
                    },
                )?
            }
        };
        let previous_use = self.previous_use.unwrap_or(StorageImagePreviousUse::NotUsedYet);
        let copied = pipelines.record_video_display_copy_to(command_buffer, &image, previous_use, KEEPER_READER);
        self.image = Some(image);
        copied?;
        self.undo = Some(RetainUndo {
            previous_use,
            window: self.window,
        });
        self.previous_use = Some(StorageImagePreviousUse::SampledRead(KEEPER_READER));
        self.window = Some(window);
        Ok(())
    }

    /// Картинка и окно хранимого показанного кадра для компоновки (`None` — показанного кадра нет).
    pub(in crate::vulkan_backend::camera) fn source(&self) -> Option<(SampledImageView, SourceWindow)> {
        let window = self.window?;
        Some((self.image.as_ref()?.sampled_view(), window))
    }

    /// Экран показал новый кадр: хранимый устарел (картинка остаётся выделенной для следующего скрытого отрезка).
    pub(in crate::vulkan_backend::camera) fn forget_shown_frame(&mut self) {
        self.window = None;
        self.undo = None;
    }

    /// Сабмит шага принят: копия выполнится, откат больше не нужен.
    pub(in crate::vulkan_backend::camera) fn commit(&mut self) {
        self.undo = None;
    }

    /// Сабмит шага не принят: копия не выполнена, хранитель возвращается к состоянию до неё.
    pub(in crate::vulkan_backend::camera) fn rollback(&mut self) {
        if let Some(undo) = self.undo.take() {
            self.previous_use = Some(undo.previous_use);
            self.window = undo.window;
        }
    }
}
