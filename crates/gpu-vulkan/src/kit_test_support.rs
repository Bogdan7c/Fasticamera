//! Блокирующие помощники для тестов других crate (`isp-vulkan`): разовая отправка с ожиданием,
//! чтение storage-картинки в `[f32; 4]`, чтение host-буфера.
//!
//! Только под `cfg(test)` и фичей `test-support`: на горячем пути ожиданий GPU нет, а здесь они — суть.
//! Все ожидания ограничены таймаутом контекста (`GpuContextConfig::submit_wait_timeout`).

use ash::vk;

use crate::color_target::{ColorTarget, ColorTargetPreviousUse};
#[cfg(any(test, feature = "test-support"))]
use crate::compute::DescriptorResource;
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::host_buffer::HostBuffer;
use crate::one_shot_queue::{CompletedWork, DrainOutcome, OneShotSubmitter, SubmitError, SubmittedWork, WorkStatus};
use crate::storage_image::{StorageImage, StorageImagePreviousUse};

/// Независимый эталон готового кадра записи (`sim-12`): перевод картинки RGB → YUV 4:2:0 на процессоре по формулам
/// стандартов, чтобы тесты своей цели кодера и видеопути сверялись не с кодом шейдера.
#[cfg(all(not(target_os = "android"), any(test, feature = "test-support")))]
pub mod yuv_reference;

/// Записывает команды замыканием, отправляет через [`OneShotSubmitter`] и ждёт завершения (ограниченно).
///
/// Возвращает [`CompletedWork`] — доказательство «fence сигнален» для `HostReadbackBuffer::seal` и
/// подтверждений проявки снимка. Таймаут — `GpuError::Timeout` (срок — `submit_wait_timeout` контекста),
/// объекты отправки при этом намеренно утекают (GPU мог их ещё читать).
pub fn run_one_shot_blocking(
    context: &GpuContext,
    record: impl FnOnce(vk::CommandBuffer) -> Result<(), GpuError>,
) -> Result<CompletedWork, GpuError> {
    run_one_shot_blocking_traced(context, record).map(|run| run.proof)
}

/// Завершённая блокирующая работа: токен отправки (чтобы отметить записанные ею буферы,
/// `HostReadbackBuffer::mark_written_by`) и доказательство завершения (для `seal`).
pub struct BlockingRun {
    /// Токен отправленной работы.
    pub work: SubmittedWork,
    /// Доказательство завершения этой же работы.
    pub proof: CompletedWork,
}

/// То же, что [`run_one_shot_blocking`], но возвращает и токен работы: `buffer.mark_written_by(&run.work)` →
/// `buffer.seal(&run.proof)`.
pub fn run_one_shot_blocking_traced(
    context: &GpuContext,
    record: impl FnOnce(vk::CommandBuffer) -> Result<(), GpuError>,
) -> Result<BlockingRun, GpuError> {
    let mut submitter = OneShotSubmitter::new(context, 1)?;
    let work = submitter.submit(Vec::new(), record).map_err(|error| match error {
        SubmitError::Record(error) | SubmitError::Gpu(error) => error,
        SubmitError::CapacityExhausted { .. } => GpuError::InvalidState {
            what: "свежая очередь без свободного слота".to_owned(),
        },
    })?;
    match submitter.drain(context.submit_wait_timeout())? {
        DrainOutcome::Drained => {}
        DrainOutcome::TimedOut { .. } => {
            return Err(GpuError::Timeout {
                step: "OneShotSubmitter::drain(run_one_shot_blocking)",
            });
        }
    }
    match submitter.poll(&work) {
        WorkStatus::Completed(proof) => Ok(BlockingRun { work, proof }),
        WorkStatus::Pending => Err(GpuError::InvalidState {
            what: "после drain работа всё ещё Pending".to_owned(),
        }),
        WorkStatus::Failed(failure) => Err(GpuError::InvalidState {
            what: format!("опрос работы не удался: {failure:?}"),
        }),
    }
}

/// Читает storage-картинку построчно сверху вниз в `[r, g, b, a]` (10-бит UNORM и fp16 раскодируются).
///
/// `current_use` — последнее использование картинки; после чтения она остаётся в той же раскладке
/// (readback не меняет состояние вызывающего). `NotUsedYet` — `InvalidState`.
pub fn read_storage_image_rgba(
    image: &StorageImage,
    current_use: StorageImagePreviousUse,
) -> Result<Vec<[f32; 4]>, GpuError> {
    crate::storage_image::readback::read_storage_image_rgba(image, current_use)
}

/// Читает «сырые» байты storage-картинки построчно сверху вниз (для сверки паритета буферов и дайджестов).
pub fn read_storage_image_bytes(
    image: &StorageImage,
    current_use: StorageImagePreviousUse,
) -> Result<Vec<u8>, GpuError> {
    crate::storage_image::readback::read_storage_image_bytes(image, current_use)
}

/// Читает цветовую цель построчно сверху вниз в `[r, g, b, a]` (8/10 бит UNORM и fp16 раскодируются).
///
/// `current_use` — последнее использование цели; после чтения она остаётся в той же раскладке
/// (readback не меняет состояние вызывающего). `NotUsedYet` — `InvalidState`.
pub fn read_color_target_rgba(
    target: &ColorTarget,
    current_use: ColorTargetPreviousUse,
) -> Result<Vec<[f32; 4]>, GpuError> {
    crate::color_target::readback::read_color_target_rgba(target, current_use)
}

/// Читает весь host-буфер. Контракт тот же, что у `HostBuffer::read_bytes`: запись GPU завершена и
/// сделана видимой хосту.
pub fn read_host_buffer(buffer: &HostBuffer) -> Result<Vec<u8>, GpuError> {
    let length = usize::try_from(buffer.size_bytes()).map_err(|_| GpuError::InvalidArgument {
        what: "размер буфера не помещается в usize".to_owned(),
    })?;
    buffer.read_bytes(0, length)
}

/// Раскодирует IEEE 754 binary16 в f32 (для тестов, которые читают fp16 из буферов).
pub fn half_to_f32(bits: u16) -> f32 {
    crate::storage_image::readback::half_to_f32(bits)
}

/// Переписывает одно слово `u32` storage-буфера КОМАНДОЙ ПЕРЕДАЧИ внутри командного буфера и делает запись видимой
/// следующим compute-проходам. Так тест воспроизводит «GPU пропатчил параметры кадра после записи CPU» (то, что делает
/// решатель совмещения при откате), не заводя отдельного шейдера. Буфер обязан быть создан с `TRANSFER_DST`
/// (`HostBufferUsage::UniformAndStorageUpdatableForTests`; продуктовый `UniformAndStorage` `TRANSFER_DST` не имеет); `ReadWriteBuffer` — единственный подходящий вид ресурса, иначе `InvalidArgument`.
///
/// Первая область барьера охватывает все прежние compute-обращения очереди к буферу (запись после чтения и записи).
/// Только для тестов: функция существует лишь с фичей `test-support` (и в тестах crate), в продуктовую сборку не входит.
#[cfg(any(test, feature = "test-support"))]
pub fn record_overwrite_storage_word(
    context: &GpuContext,
    command_buffer: vk::CommandBuffer,
    target: DescriptorResource,
    byte_offset: u64,
    word: u32,
) -> Result<(), GpuError> {
    let DescriptorResource::ReadWriteBuffer { buffer, range_bytes } = target else {
        return Err(GpuError::InvalidArgument {
            what: "перезапись слова: нужен ресурс ReadWriteBuffer".to_owned(),
        });
    };
    if !byte_offset.is_multiple_of(4) || byte_offset + 4 > range_bytes {
        return Err(GpuError::InvalidArgument {
            what: format!("перезапись слова по смещению {byte_offset} вне буфера {range_bytes} байт или не кратна 4"),
        });
    }
    let before = vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE);
    let after = vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .dst_access_mask(vk::AccessFlags2::UNIFORM_READ | vk::AccessFlags2::SHADER_STORAGE_READ);
    let device = context.device();
    // SAFETY: командный буфер в состоянии записи вне рендеринга (контракт вызывающего); буфер создан с TRANSFER_DST
    // (контракт выше); смещение и размер кратны 4 и внутри буфера (проверено).
    unsafe {
        device.cmd_pipeline_barrier2(
            command_buffer,
            &vk::DependencyInfo::default().memory_barriers(&[before]),
        );
        device.cmd_update_buffer(command_buffer, buffer, byte_offset, &word.to_ne_bytes());
        device.cmd_pipeline_barrier2(command_buffer, &vk::DependencyInfo::default().memory_barriers(&[after]));
    }
    Ok(())
}
