//! [`HostBuffer`] — буфер в памяти, видимой CPU, отображённый на всё время жизни (persistently mapped).
//!
//! Два сценария сессии 07:
//! * **параметры кадра** (`UniformParameters`): CPU пишет `IspParams` перед сабмитом, шейдер читает
//!   как uniform-блок; буфер на слот кадра, чтобы не переписать то, что GPU ещё читает;
//! * **статистика** (`ReadWriteStorage`): шейдер копит суммы по плиткам, CPU читает их после fence слота.
//!
//! # Когерентность памяти
//! Память выделяется с `HOST_VISIBLE | HOST_COHERENT` (спецификация гарантирует хотя бы один такой
//! тип), поэтому ручные `vkFlushMappedMemoryRanges`/`vkInvalidateMappedMemoryRanges` не нужны:
//! * CPU → GPU: записи хоста до `vkQueueSubmit*` видимы командам сабмита — сабмит сам выполняет
//!   «операцию домена хоста» (спецификация, «Host Write Ordering Guarantees»);
//! * GPU → CPU: шейдер пишет, затем барьер `COMPUTE_SHADER/SHADER_STORAGE_WRITE → HOST/HOST_READ`
//!   ([`HostBuffer::record_compute_write_to_host_read`]), затем CPU дожидается fence сабмита и только
//!   потом читает ([`HostBuffer::read_bytes`]). Без fence чтение вернёт недописанные данные.
//!
//! Чтение и запись — копированием с проверкой границ (`InvalidArgument` при выходе за размер), сырых
//! указателей наружу нет. Единственный срез наружу — [`HostBuffer::mapped_bytes_mut`] у буфера, который
//! шейдер только читает.

use std::ptr::NonNull;

use ash::vk;

use crate::compute::DescriptorResource;
use crate::context::{GpuContext, MemoryLocation};
use crate::error::{GpuError, run_step};
use crate::live_objects::{OwnedBuffer, OwnedDeviceMemory};

/// Для чего буфер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostBufferUsage {
    /// Uniform-параметры (`UNIFORM_BUFFER`).
    UniformParameters,
    /// Storage-буфер чтения-записи (`STORAGE_BUFFER`), обнуляемый командой ([`HostBuffer::record_clear_for_compute`])
    /// и пригодный как приёмник копирования (`TRANSFER_DST`, readback).
    ReadWriteStorage,
    /// Storage-буфер «CPU пишет, шейдер только читает» (`STORAGE_BUFFER | TRANSFER_SRC`): данные экземпляров
    /// растрового прохода (`raster`) в вершинном шейдере, а также staging-источник копирования в картинку
    /// (`SampledTexture`). Привязывается как [`BindingKind::ReadOnlyStorageBuffer`](crate::compute::BindingKind).
    ReadOnlyStorage,
    /// Общий буфер, который CPU заполняет исходными параметрами, compute-шейдер может пропатчить как
    /// `STORAGE_BUFFER`, а последующие compute-проходы читают как `UNIFORM_BUFFER` (`UNIFORM | STORAGE`).
    UniformAndStorage,
    /// Как [`Self::UniformAndStorage`], плюс приёмник обновления (`TRANSFER_DST`): тест перезаписывает слово блока
    /// командой `vkCmdUpdateBuffer` и так воспроизводит «GPU пропатчил параметры кадра после записи CPU», не заводя
    /// отдельного шейдера. Только для тестов: в продуктовую сборку не входит, продукт `TRANSFER_DST` у блока не просит.
    #[cfg(any(test, feature = "test-support"))]
    UniformAndStorageUpdatableForTests,
}

impl HostBufferUsage {
    fn vk_usage(self) -> vk::BufferUsageFlags {
        match self {
            Self::UniformParameters => vk::BufferUsageFlags::UNIFORM_BUFFER,
            Self::ReadWriteStorage => vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            Self::ReadOnlyStorage => vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            Self::UniformAndStorage => vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER,
            #[cfg(any(test, feature = "test-support"))]
            Self::UniformAndStorageUpdatableForTests => {
                vk::BufferUsageFlags::UNIFORM_BUFFER
                    | vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_DST
            }
        }
    }

    /// Буфер этого вида и привязывается как uniform (основное назначение), и принимает storage-привязку записи-чтения.
    fn is_uniform_and_storage(self) -> bool {
        match self {
            Self::UniformAndStorage => true,
            #[cfg(any(test, feature = "test-support"))]
            Self::UniformAndStorageUpdatableForTests => true,
            Self::UniformParameters | Self::ReadWriteStorage | Self::ReadOnlyStorage => false,
        }
    }
}

/// Буфер + память + постоянное отображение. Порядок полей = порядок уничтожения: буфер → память
/// (отображение снимается в `Drop` до освобождения памяти).
pub struct HostBuffer {
    buffer: OwnedBuffer,
    memory: OwnedDeviceMemory,
    /// Начало отображения (`size_bytes` байт), валидно до `Drop`.
    mapped: NonNull<u8>,
    size_bytes: u64,
    usage: HostBufferUsage,
    context: GpuContext,
}

// SAFETY: отображение принадлежит только этому буферу; запись идёт через `&mut self`, чтение — через
// `&self` копированием, поэтому гонок данных на стороне CPU нет. Хэндлы Vulkan можно использовать из
// любого потока (внешняя синхронизация нужна только для очереди — она под замком контекста).
unsafe impl Send for HostBuffer {}
// SAFETY: см. выше — через `&self` доступно только чтение копированием.
unsafe impl Sync for HostBuffer {}

impl std::fmt::Debug for HostBuffer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "HostBuffer({:?}, {} байт)", self.usage, self.size_bytes)
    }
}

impl HostBuffer {
    /// Создаёт буфер `size_bytes` (> 0) и отображает его. Содержимое обнулено.
    pub fn new(context: &GpuContext, size_bytes: u64, usage: HostBufferUsage) -> Result<Self, GpuError> {
        Self::create(context, size_bytes, usage, MemoryLocation::HostVisibleCoherent)
    }

    /// Как [`Self::new`], но для буфера, который CPU в основном ЧИТАЕТ большими объёмами (картинка окна стенда
    /// алгоритмов): память выбирается кэшируемой, если такой когерентный тип есть (иначе — как у [`Self::new`]).
    /// Запись CPU в кэшируемую память не медленнее, но буферы продукта остаются на прежнем выборе памяти.
    pub fn new_for_cpu_reads(context: &GpuContext, size_bytes: u64, usage: HostBufferUsage) -> Result<Self, GpuError> {
        Self::create(
            context,
            size_bytes,
            usage,
            MemoryLocation::HostVisibleCoherentPreferCached,
        )
    }

    fn create(
        context: &GpuContext,
        size_bytes: u64,
        usage: HostBufferUsage,
        location: MemoryLocation,
    ) -> Result<Self, GpuError> {
        if size_bytes == 0 {
            return Err(GpuError::InvalidArgument {
                what: "HostBuffer нулевого размера".to_owned(),
            });
        }
        let length = usize::try_from(size_bytes).map_err(|_| GpuError::InvalidArgument {
            what: format!("HostBuffer {size_bytes} байт не помещается в адресное пространство"),
        })?;
        let device = context.device();
        let info = vk::BufferCreateInfo::default()
            .size(size_bytes)
            .usage(usage.vk_usage())
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: устройство валидно; info — живая локальная структура.
        let buffer = OwnedBuffer::from_raw(
            context,
            run_step(
                unsafe { device.create_buffer(&info, None) },
                "vkCreateBuffer(HostBuffer)",
            )?,
        );
        // SAFETY: буфер только что создан этим устройством.
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer.handle()) };
        let memory = context.allocate_memory(requirements, location, "HostBuffer")?;
        // SAFETY: память подобрана по требованиям буфера и ещё не привязана; смещение 0.
        run_step(
            unsafe { device.bind_buffer_memory(buffer.handle(), memory.handle(), 0) },
            "vkBindBufferMemory(HostBuffer)",
        )?;
        // SAFETY: память host-visible, ещё не отображена; отображаем всё выделение (WHOLE_SIZE).
        let address = run_step(
            unsafe { device.map_memory(memory.handle(), 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()) },
            "vkMapMemory(HostBuffer)",
        )?;
        let mapped = NonNull::new(address.cast::<u8>()).ok_or(GpuError::InvalidState {
            what: "vkMapMemory вернул нулевой указатель".to_owned(),
        })?;
        // SAFETY: отображение длиной ≥ size_bytes (requirements.size ≥ size), GPU буфер ещё не видел.
        unsafe { std::ptr::write_bytes(mapped.as_ptr(), 0, length) };
        Ok(Self {
            buffer,
            memory,
            mapped,
            size_bytes,
            usage,
            context: context.clone(),
        })
    }

    /// Размер, байт.
    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    /// Назначение буфера.
    pub fn usage(&self) -> HostBufferUsage {
        self.usage
    }

    /// Копирует `bytes` в буфер начиная с `offset`. Выход за размер — `InvalidArgument`, буфер не меняется.
    ///
    /// Контракт: GPU сейчас не читает этот буфер (fence слота, которому он принадлежит, сигнален).
    pub fn write_bytes(&mut self, offset: u64, bytes: &[u8]) -> Result<(), GpuError> {
        let start = self.checked_range(offset, bytes.len())?;
        // SAFETY: диапазон start..start+len проверен внутри отображения; источник — чужой срез, не пересекается.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapped.as_ptr().add(start), bytes.len()) };
        Ok(())
    }

    /// Отображённая память буфера целиком: писать прямо в неё, без промежуточной копии (ПК: кадр сцены читается с
    /// диска сразу в память, которую читает шейдер; `sim-08`).
    ///
    /// Только для [`HostBufferUsage::ReadOnlyStorage`] (иначе `InvalidState`): такой буфер видеокарта лишь читает,
    /// поэтому пока жив срез, в эту память не пишет никто, кроме его держателя. У буферов, в которые пишет шейдер,
    /// ссылка `&mut [u8]` обещала бы Rust то, чего на самом деле нет.
    ///
    /// Контракт тот же, что у [`Self::write_bytes`]: GPU сейчас этот буфер не читает (fence-ы всех сабмитов,
    /// бравших его, сигнальны), иначе картинка получится из двух кадров.
    pub fn mapped_bytes_mut(&mut self) -> Result<&mut [u8], GpuError> {
        if self.usage != HostBufferUsage::ReadOnlyStorage {
            return Err(GpuError::InvalidState {
                what: format!(
                    "прямая запись возможна только в буфер ReadOnlyStorage, а это {:?}",
                    self.usage
                ),
            });
        }
        let length = usize::try_from(self.size_bytes).map_err(|_| GpuError::InvalidState {
            what: "размер HostBuffer не помещается в адресное пространство".to_owned(),
        })?;
        // SAFETY: отображение длиной не меньше `size_bytes` живо до `Drop`, а срез не переживёт `&mut self`;
        // байты инициализированы (обнулены при создании); `&mut self` исключает другие обращения CPU; видеокарта
        // в буфер этого вида не пишет.
        Ok(unsafe { std::slice::from_raw_parts_mut(self.mapped.as_ptr(), length) })
    }

    /// Первые `length` байт отображения срезом, без копии (ПК: готовый кадр записи, который приёмник держит у себя).
    /// Длина обрезается по размеру буфера.
    ///
    /// # Safety
    /// Пока жив срез, в эту память не пишет никто: запись GPU завершена (fence сабмита пройден) и видна хосту, а новый
    /// сабмит с этим буфером не отправляется, пока срез не отпущен.
    #[cfg(not(target_os = "android"))]
    pub(crate) unsafe fn mapped_bytes_until_reused(&self, length: usize) -> &[u8] {
        let length = usize::try_from(self.size_bytes).map_or(0, |size| size.min(length));
        // SAFETY: отображение длиной не меньше `size_bytes` живо до `Drop`, байты инициализированы (обнулены при
        // создании); отсутствие записей на время жизни среза гарантирует вызывающий (см. выше).
        unsafe { std::slice::from_raw_parts(self.mapped.as_ptr(), length) }
    }

    /// Читает `length` байт с `offset`. Выход за размер — `InvalidArgument`.
    ///
    /// Контракт: запись GPU завершена (fence сабмита дождались) и сделана видимой хосту барьером
    /// [`Self::record_compute_write_to_host_read`]; иначе прочитаются недописанные данные.
    pub fn read_bytes(&self, offset: u64, length: usize) -> Result<Vec<u8>, GpuError> {
        let start = self.checked_range(offset, length)?;
        let mut bytes = vec![0_u8; length];
        // Копируем сырым указателем, НЕ создавая `&[u8]` над отображённой памятью: её может писать
        // другой агент (GPU), а Rust-ссылка обещала бы неизменность на всё время своей жизни — нарушение
        // контракта вызывающего (чтение до fence) превратилось бы в UB из безопасной функции. Сырое
        // копирование в худшем случае вернёт недописанные байты, о чём и говорит контракт.
        // SAFETY: start..start+length проверен внутри отображения (живого до `Drop`); приёмник — свой
        // только что выделенный вектор той же длины, области не пересекаются; `u8` не имеет
        // недопустимых значений, поэтому любые байты источника корректны.
        unsafe { std::ptr::copy_nonoverlapping(self.mapped.as_ptr().add(start), bytes.as_mut_ptr(), length) };
        Ok(bytes)
    }

    /// Ресурс для привязки по основному назначению буфера (для `UniformAndStorage` — uniform-привязка).
    pub fn binding(&self) -> DescriptorResource {
        let buffer = self.buffer.handle();
        let range_bytes = self.size_bytes;
        match self.usage {
            HostBufferUsage::ReadWriteStorage => DescriptorResource::ReadWriteBuffer { buffer, range_bytes },
            HostBufferUsage::ReadOnlyStorage => DescriptorResource::ReadOnlyBuffer { buffer, range_bytes },
            HostBufferUsage::UniformParameters | HostBufferUsage::UniformAndStorage => {
                DescriptorResource::UniformBuffer { buffer, range_bytes }
            }
            #[cfg(any(test, feature = "test-support"))]
            HostBufferUsage::UniformAndStorageUpdatableForTests => {
                DescriptorResource::UniformBuffer { buffer, range_bytes }
            }
        }
    }

    /// Storage-привязка записи-чтения для `ReadWriteStorage` и `UniformAndStorage`.
    pub fn storage_binding(&self) -> Result<DescriptorResource, GpuError> {
        if self.usage == HostBufferUsage::ReadWriteStorage || self.usage.is_uniform_and_storage() {
            Ok(DescriptorResource::ReadWriteBuffer {
                buffer: self.buffer.handle(),
                range_bytes: self.size_bytes,
            })
        } else {
            Err(GpuError::InvalidState {
                what: format!("буфер {:?} не поддерживает storage-привязку на запись", self.usage),
            })
        }
    }

    /// Обнуляет буфер командой GPU (`vkCmdFillBuffer`) и делает нули видимыми compute-шейдеру
    /// (накопление статистики начинается с нуля). Только для `ReadWriteStorage`.
    ///
    /// Первая область барьера перед заливкой — прошлые чтения хоста не в счёт (их порядок задаёт fence),
    /// поэтому ждём только прежние compute-записи этой очереди (запись после записи).
    pub fn record_clear_for_compute(&self, command_buffer: vk::CommandBuffer) -> Result<(), GpuError> {
        if self.usage != HostBufferUsage::ReadWriteStorage {
            return Err(GpuError::InvalidState {
                what: format!(
                    "обнулять командой можно только ReadWriteStorage, а буфер {:?}",
                    self.usage
                ),
            });
        }
        let device = self.context.device();
        let before_fill = self.barrier(
            (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            (vk::PipelineStageFlags2::CLEAR, vk::AccessFlags2::TRANSFER_WRITE),
        );
        let after_fill = self.barrier(
            (vk::PipelineStageFlags2::CLEAR, vk::AccessFlags2::TRANSFER_WRITE),
            (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
        );
        // SAFETY: командный буфер в состоянии записи (контракт вызывающего), вне рендеринга; буфер с
        // usage TRANSFER_DST; размер заливки — весь буфер (WHOLE_SIZE).
        unsafe {
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[before_fill]),
            );
            device.cmd_fill_buffer(command_buffer, self.buffer.handle(), 0, vk::WHOLE_SIZE, 0);
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[after_fill]),
            );
        }
        Ok(())
    }

    /// Читает слова `u32` с `offset_bytes` в `destination` БЕЗ выделения памяти (в отличие от [`Self::read_bytes`],
    /// которая возвращает новый `Vec`): для горячего пути, где читатель держит свой буфер приёма. Слова — в
    /// родном порядке байт хоста, как их пишет GPU. Выход за размер буфера — `InvalidArgument`, `destination`
    /// не меняется.
    ///
    /// Контракт тот же, что у [`Self::read_bytes`]: запись GPU завершена (fence дождались) и сделана видимой хосту.
    pub fn read_words_into(&self, offset_bytes: u64, destination: &mut [u32]) -> Result<(), GpuError> {
        let length_bytes = std::mem::size_of_val(destination);
        let start = self.checked_range(offset_bytes, length_bytes)?;
        // Копируем побайтово сырым указателем по той же причине, что в `read_bytes` (ссылку над памятью, которую
        // пишет GPU, не создаём), и в `*mut u8`, чтобы не зависеть от выравнивания отображения.
        // SAFETY: start..start+length_bytes проверен внутри отображения (живого до `Drop`); приёмник — чужой
        // изменяемый срез `u32` ровно той же длины в байтах, области не пересекаются; у `u32` нет
        // недопустимых значений.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.mapped.as_ptr().add(start),
                destination.as_mut_ptr().cast::<u8>(),
                length_bytes,
            );
        }
        Ok(())
    }

    /// Готовит буфер к накоплению «сводки шейдера» (`shader_summary`): одной последовательностью команд
    /// записывает `header_words` в начало буфера (`vkCmdUpdateBuffer`) и обнуляет `zeroed_words` слов, начиная со
    /// слова `zeroed_first_word` (`vkCmdFillBuffer`), затем делает обе записи видимыми compute-шейдеру.
    /// Только для `ReadWriteStorage`. Ничего не меняет вне этих двух диапазонов.
    ///
    /// Обе команды — «передача» с точки зрения синхронизации (`ALL_TRANSFER`), поэтому барьеры названы по ней.
    /// Барьер ПЕРЕД записью ждёт прежние обращения compute-шейдера к буферу (запись после записи и после чтения);
    /// чтение хоста порядком задаёт fence слота, как у [`Self::record_clear_for_compute`].
    ///
    /// Ограничения Vulkan проверяются ДО записи команд (`InvalidArgument`): `vkCmdUpdateBuffer` принимает не
    /// больше 65536 байт, оба диапазона внутри буфера.
    pub fn record_write_header_and_zero_range_for_compute(
        &self,
        command_buffer: vk::CommandBuffer,
        header_words: &[u32],
        zeroed_first_word: u64,
        zeroed_words: u64,
    ) -> Result<(), GpuError> {
        if self.usage != HostBufferUsage::ReadWriteStorage {
            return Err(GpuError::InvalidState {
                what: format!(
                    "заголовок и обнуление командой возможны только у ReadWriteStorage, а буфер {:?}",
                    self.usage
                ),
            });
        }
        let word_bytes = std::mem::size_of::<u32>() as u64;
        // Слова `u32` как байты в родном порядке (так их и читает шейдер) — без выделения памяти: функция идёт
        // на горячем пути записи кадра.
        // SAFETY: `u8` не требует выравнивания, длина в байтах = длина среза × 4, память живёт, пока жив срез.
        let header_bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(header_words.as_ptr().cast::<u8>(), std::mem::size_of_val(header_words))
        };
        let header_length = header_bytes.len() as u64;
        // `vkCmdUpdateBuffer`: размер ≤ 65536 и кратен 4 (кратность даёт `u32`), внутри буфера.
        const MAX_UPDATE_BYTES: u64 = 65536;
        let zero_offset = zeroed_first_word.checked_mul(word_bytes);
        let zero_length = zeroed_words.checked_mul(word_bytes);
        let zero_end = zero_offset
            .zip(zero_length)
            .and_then(|(offset, length)| offset.checked_add(length));
        let (Some(zero_offset), Some(zero_length), Some(zero_end)) = (zero_offset, zero_length, zero_end) else {
            return Err(GpuError::InvalidArgument {
                what: "диапазон обнуления переполняет u64".to_owned(),
            });
        };
        if header_length > MAX_UPDATE_BYTES || header_length > self.size_bytes || zero_end > self.size_bytes {
            return Err(GpuError::InvalidArgument {
                what: format!(
                    "заголовок {header_length} байт и обнуление {zero_offset}+{zero_length} байт не помещаются в буфер {} байт (обновление ≤ {MAX_UPDATE_BYTES})",
                    self.size_bytes
                ),
            });
        }
        let device = self.context.device();
        let before_transfer = self.barrier(
            (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            (vk::PipelineStageFlags2::ALL_TRANSFER, vk::AccessFlags2::TRANSFER_WRITE),
        );
        let after_transfer = self.barrier(
            (vk::PipelineStageFlags2::ALL_TRANSFER, vk::AccessFlags2::TRANSFER_WRITE),
            (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
        );
        // SAFETY: командный буфер в состоянии записи (контракт вызывающего), вне рендеринга; буфер с usage
        // TRANSFER_DST; смещения и размеры кратны 4 и внутри буфера (проверено выше).
        unsafe {
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[before_transfer]),
            );
            if !header_bytes.is_empty() {
                device.cmd_update_buffer(command_buffer, self.buffer.handle(), 0, header_bytes);
            }
            if zero_length > 0 {
                device.cmd_fill_buffer(command_buffer, self.buffer.handle(), zero_offset, zero_length, 0);
            }
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[after_transfer]),
            );
        }
        Ok(())
    }

    /// Делает записи compute-шейдера видимыми хосту (перед чтением после fence).
    pub fn record_compute_write_to_host_read(&self, command_buffer: vk::CommandBuffer) {
        let barrier = self.barrier(
            (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            (vk::PipelineStageFlags2::HOST, vk::AccessFlags2::HOST_READ),
        );
        // SAFETY: командный буфер в состоянии записи (контракт вызывающего); буфер принадлежит устройству.
        unsafe {
            self.context.device().cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[barrier]),
            );
        }
    }

    /// Делает записи compute-шейдера в storage-буфер видимыми последующим compute-проходам как `UNIFORM_BUFFER`.
    pub fn record_compute_write_to_uniform_read(&self, command_buffer: vk::CommandBuffer) {
        let barrier = self.barrier(
            (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            (vk::PipelineStageFlags2::COMPUTE_SHADER, vk::AccessFlags2::UNIFORM_READ),
        );
        // SAFETY: командный буфер в состоянии записи (контракт вызывающего); буфер принадлежит устройству.
        unsafe {
            self.context.device().cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[barrier]),
            );
        }
    }

    /// Сам `VkBuffer` (для копирования внутри crate: readback картинок, загрузка `SampledTexture`).
    pub(crate) fn buffer_handle(&self) -> vk::Buffer {
        self.buffer.handle()
    }

    /// Барьер всего буфера между двумя областями `(стадия, доступ)`.
    fn barrier(
        &self,
        (source_stage, source_access): (vk::PipelineStageFlags2, vk::AccessFlags2),
        (destination_stage, destination_access): (vk::PipelineStageFlags2, vk::AccessFlags2),
    ) -> vk::BufferMemoryBarrier2<'static> {
        vk::BufferMemoryBarrier2::default()
            .src_stage_mask(source_stage)
            .src_access_mask(source_access)
            .dst_stage_mask(destination_stage)
            .dst_access_mask(destination_access)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(self.buffer.handle())
            .offset(0)
            .size(vk::WHOLE_SIZE)
    }

    /// Проверяет диапазон `offset..offset+length` и возвращает начало как `usize`.
    fn checked_range(&self, offset: u64, length: usize) -> Result<usize, GpuError> {
        let end = u64::try_from(length).ok().and_then(|length| offset.checked_add(length));
        match end {
            Some(end) if end <= self.size_bytes => usize::try_from(offset).map_err(|_| GpuError::InvalidArgument {
                what: format!("смещение {offset} не помещается в usize"),
            }),
            _ => Err(GpuError::InvalidArgument {
                what: format!("диапазон {offset}+{length} байт вне буфера {} байт", self.size_bytes),
            }),
        }
    }
}

impl Drop for HostBuffer {
    fn drop(&mut self) {
        // SAFETY: память отображена в `new` и с тех пор не снималась; GPU закончил с буфером (инвариант
        // владельца, как у всех `Owned*`). Память освободится после — полем `memory`.
        unsafe { self.context.device().unmap_memory(self.memory.handle()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::test_support::gpu_context_or_skip;
    use crate::live_objects::LiveObjectKind;

    #[test]
    fn writes_and_reads_are_bounds_checked_and_do_not_touch_neighbouring_bytes() {
        let Some(context) = gpu_context_or_skip() else { return };
        let baseline = context.live_objects();
        {
            let mut buffer = HostBuffer::new(&context, 16, HostBufferUsage::UniformParameters).unwrap();
            assert_eq!(buffer.read_bytes(0, 16).unwrap(), vec![0; 16], "новый буфер обнулён");
            buffer.write_bytes(4, &[1, 2, 3, 4]).unwrap();
            assert_eq!(
                buffer.read_bytes(0, 16).unwrap(),
                vec![0, 0, 0, 0, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0]
            );
            // Выход за границу — ошибка и буфер не меняется.
            let error = buffer.write_bytes(14, &[9, 9, 9]).unwrap_err();
            assert!(matches!(error, GpuError::InvalidArgument { .. }), "{error:?}");
            assert!(buffer.read_bytes(15, 2).is_err());
            assert!(buffer.read_bytes(u64::MAX, 1).is_err(), "переполнение смещения");
            assert_eq!(buffer.read_bytes(12, 4).unwrap(), vec![0; 4]);
            assert_eq!(context.live_objects().count(LiveObjectKind::Buffer), 1);
            assert_eq!(context.live_objects().count(LiveObjectKind::DeviceMemory), 1);
        }
        assert_eq!(context.live_objects(), baseline);
    }

    #[test]
    fn direct_mapped_write_reaches_the_buffer_and_only_read_only_storage_allows_it() {
        let Some(context) = gpu_context_or_skip() else { return };
        let mut frame = HostBuffer::new(&context, 8, HostBufferUsage::ReadOnlyStorage).unwrap();
        frame.mapped_bytes_mut().unwrap()[2..5].copy_from_slice(&[7, 8, 9]);
        assert_eq!(frame.read_bytes(0, 8).unwrap(), vec![0, 0, 7, 8, 9, 0, 0, 0]);
        assert_eq!(frame.mapped_bytes_mut().unwrap().len(), 8);
        // Буфер, в который пишет шейдер, ссылку наружу не отдаёт и остаётся нетронутым.
        let mut written_by_gpu = HostBuffer::new(&context, 8, HostBufferUsage::ReadWriteStorage).unwrap();
        let refused = written_by_gpu.mapped_bytes_mut();
        assert!(matches!(refused, Err(GpuError::InvalidState { .. })), "{refused:?}");
        assert_eq!(written_by_gpu.read_bytes(0, 8).unwrap(), vec![0; 8]);
    }

    #[test]
    fn zero_size_is_rejected_and_uniform_buffer_cannot_be_cleared_by_gpu() {
        let Some(context) = gpu_context_or_skip() else { return };
        let baseline = context.live_objects();
        assert!(HostBuffer::new(&context, 0, HostBufferUsage::ReadWriteStorage).is_err());
        assert_eq!(context.live_objects(), baseline);
        let uniform = HostBuffer::new(&context, 8, HostBufferUsage::UniformParameters).unwrap();
        let error = context
            .run_one_shot(|command_buffer| uniform.record_clear_for_compute(command_buffer))
            .unwrap_err();
        assert!(matches!(error, GpuError::InvalidState { .. }), "{error:?}");
        assert!(matches!(
            uniform.binding(),
            DescriptorResource::UniformBuffer { range_bytes: 8, .. }
        ));
    }

    #[test]
    fn gpu_clear_zeroes_the_whole_buffer() {
        let Some(context) = gpu_context_or_skip() else { return };
        let mut buffer = HostBuffer::new(&context, 12, HostBufferUsage::ReadWriteStorage).unwrap();
        buffer.write_bytes(0, &[0xAB; 12]).unwrap();
        context
            .run_one_shot(|command_buffer| {
                buffer.record_clear_for_compute(command_buffer)?;
                buffer.record_compute_write_to_host_read(command_buffer);
                Ok(())
            })
            .unwrap();
        assert_eq!(buffer.read_bytes(0, 12).unwrap(), vec![0; 12]);
        assert_eq!(
            context.validation_report().errors,
            0,
            "{:?}",
            context.validation_report()
        );
    }

    #[test]
    fn uniform_and_storage_supports_both_bindings_and_barrier() {
        let Some(context) = gpu_context_or_skip() else { return };
        let baseline = context.live_objects();
        {
            let mut buf = HostBuffer::new(&context, 32, HostBufferUsage::UniformAndStorage).unwrap();
            buf.write_bytes(0, &[7; 32]).unwrap();
            assert!(matches!(
                buf.binding(),
                DescriptorResource::UniformBuffer { range_bytes: 32, .. }
            ));
            assert!(matches!(
                buf.storage_binding().unwrap(),
                DescriptorResource::ReadWriteBuffer { range_bytes: 32, .. }
            ));
            context
                .run_one_shot(|cb| {
                    buf.record_compute_write_to_uniform_read(cb);
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(context.live_objects(), baseline);
        assert_eq!(context.validation_report().errors, 0);
    }

    #[test]
    fn updatable_uniform_and_storage_takes_a_transfer_word_overwrite_and_keeps_the_other_bytes() {
        use crate::kit_test_support::record_overwrite_storage_word;
        let Some(context) = gpu_context_or_skip() else { return };
        let baseline = context.live_objects();
        {
            let mut buf = HostBuffer::new(&context, 32, HostBufferUsage::UniformAndStorageUpdatableForTests).unwrap();
            buf.write_bytes(0, &[7; 32]).unwrap();
            // Привязки те же, что у `UniformAndStorage`: uniform по умолчанию и storage на запись.
            assert!(matches!(
                buf.binding(),
                DescriptorResource::UniformBuffer { range_bytes: 32, .. }
            ));
            let storage = buf.storage_binding().unwrap();
            assert!(matches!(
                storage,
                DescriptorResource::ReadWriteBuffer { range_bytes: 32, .. }
            ));
            context
                .run_one_shot(|cb| {
                    record_overwrite_storage_word(&context, cb, storage, 8, 0xDEAD_BEEF)?;
                    // Запись передачи должна стать видимой хосту до чтения после fence.
                    let barrier = vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
                        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                        .dst_access_mask(vk::AccessFlags2::HOST_READ);
                    // SAFETY: командный буфер в состоянии записи вне рендеринга (контракт `run_one_shot`).
                    unsafe {
                        context
                            .device()
                            .cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&[barrier]));
                    }
                    Ok(())
                })
                .unwrap();
            let bytes = buf.read_bytes(0, 32).unwrap();
            assert_eq!(&bytes[8..12], &0xDEAD_BEEF_u32.to_ne_bytes(), "слово перезаписано");
            assert!(
                bytes[..8].iter().chain(&bytes[12..]).all(|&byte| byte == 7),
                "остальные байты не тронуты"
            );
        }
        assert_eq!(context.live_objects(), baseline);
        assert_eq!(context.validation_report().errors, 0);
    }
}
