//! Память кадров настольной сборки и их импорт в видеокарту (`sim-08`, E71).
//!
//! На телефоне кадр камеры — `AHardwareBuffer`, который шейдер читает без копии. На ПК его роль играет буфер в
//! памяти, видимой процессору и видеокарте ([`HostBuffer`]): источник читает кадр с диска прямо в него, а шейдер
//! берёт упакованный RAW10 оттуда же тем же входом `MosaicSource::PackedRaw10`, что на телефоне.
//!
//! Три части:
//! * [`GpuContextSlot`] — контекст видеокарты появляется, когда показ открыт; камера и память берут его здесь;
//! * [`GpuFrameMemory`] — выдаёт источнику буферы кадров ([`FrameMemory`]);
//! * [`PackedRawImporter`] — по адресу кадра потока находит его буфер и отдаёт шейдеру.
//!
//! Главный инвариант: память не уничтожается под читающей видеокартой (иначе она зависает, `sim-02`). Буфер держат
//! двое: тот, кто его получил у [`GpuFrameMemory`], и импортёр — пока не завершились сабмиты, читавшие буфер.
//! Уничтожил владелец раньше — память переезжает в общую часть и живёт до конца последнего сабмита.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use camera_contract::raw_format::RawFormat;
use camera_source::{FrameBuffer, FrameMemory, FrameMemoryError, FrameMemoryLayout};
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::{BufferAcquire, ReleaseTarget};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use raw_frame_stream::RawFrameLease;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, CameraImporterFactory, SubmissionSerial};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

/// Пикселей в одной группе RAW10.
const RAW10_GROUP_PIXELS: u64 = 4;
/// Байт в одной группе RAW10.
const RAW10_GROUP_BYTES: u64 = 5;
/// Шейдер читает буфер 32-битными словами: размер буфера видеокарты кратен четырём байтам.
const SHADER_WORD_BYTES: usize = 4;

/// Что сейчас с видеокартой настольной сборки.
#[derive(Default)]
enum GpuState {
    /// Показ ещё не открывался.
    #[default]
    NotOpened,
    /// Показ открыт: вот его контекст.
    Ready(GpuContext),
    /// Видеокарта не поднялась, причина словами.
    Failed(String),
}

/// Общий слот контекста видеокарты: кладёт показ, читают память кадров и запуск. Клоны смотрят на один слот.
#[derive(Clone, Default)]
pub struct GpuContextSlot {
    state: Arc<Mutex<GpuState>>,
}

impl GpuContextSlot {
    /// Показ открыт: его контекст теперь доступен.
    pub fn publish(&self, context: GpuContext) {
        *self.lock() = GpuState::Ready(context);
    }

    /// Видеокарта не поднялась.
    pub fn fail(&self, reason: String) {
        *self.lock() = GpuState::Failed(reason);
    }

    /// Причина, по которой видеокарта не поднялась (`None` — поднялась или показ ещё не открывался).
    pub fn failure(&self) -> Option<String> {
        match &*self.lock() {
            GpuState::Failed(reason) => Some(reason.clone()),
            GpuState::NotOpened | GpuState::Ready(_) => None,
        }
    }

    /// Контекст показа или причина, почему его нет.
    fn context(&self) -> Result<GpuContext, FrameMemoryError> {
        let reason = match &*self.lock() {
            GpuState::Ready(context) => return Ok(context.clone()),
            GpuState::NotOpened => "показ ещё не открыт".to_owned(),
            GpuState::Failed(reason) => format!("видеокарта не поднялась: {reason}"),
        };
        Err(FrameMemoryError::Unavailable { reason })
    }

    fn lock(&self) -> MutexGuard<'_, GpuState> {
        // Под замком только присваивания и клоны: отравление чужой паникой состояния не портит.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Одно выделение памяти под кадр: то, что переживает владельца буфера, пока его читает видеокарта.
struct FrameAllocation {
    layout: FrameMemoryLayout,
    /// Описание буфера для шейдера.
    source: MosaicSource,
    /// Сюда память переезжает, когда владелец уничтожил свой [`FrameBuffer`]. Уничтожается вместе с выделением.
    parked: Mutex<Option<HostBuffer>>,
}

/// Живые буферы кадров по адресу их [`FrameBuffer::handle`]. Клоны смотрят на один реестр: по нему все импортёры
/// приложения (видоискатель, снимок, вторая камера) находят буфер кадра.
#[derive(Clone, Default)]
pub struct FrameRegistry {
    live: Arc<Mutex<HashMap<usize, Arc<FrameAllocation>>>>,
}

impl FrameRegistry {
    fn register(&self, address: usize, allocation: Arc<FrameAllocation>) {
        self.lock().insert(address, allocation);
    }

    fn unregister(&self, address: usize) {
        self.lock().remove(&address);
    }

    fn find(&self, address: usize) -> Option<Arc<FrameAllocation>> {
        self.lock().get(&address).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<usize, Arc<FrameAllocation>>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Память кадров на видеокарте показа.
pub struct GpuFrameMemory {
    context: GpuContextSlot,
    registry: FrameRegistry,
}

impl GpuFrameMemory {
    /// Память на контексте из `context`; выданные буферы регистрируются в `registry`.
    pub fn new(context: GpuContextSlot, registry: FrameRegistry) -> Self {
        Self { context, registry }
    }
}

impl FrameMemory for GpuFrameMemory {
    fn allocate(&self, layout: FrameMemoryLayout) -> Result<Box<dyn FrameBuffer>, FrameMemoryError> {
        let failed = |reason: String| FrameMemoryError::AllocationFailed {
            bytes: layout.frame_bytes,
            reason,
        };
        check_layout(layout).map_err(&failed)?;
        let context = self.context.context()?;
        let gpu_bytes = layout
            .frame_bytes
            .checked_next_multiple_of(SHADER_WORD_BYTES)
            .ok_or_else(|| failed("размер кадра не округляется до слова шейдера".to_owned()))?;
        // Память с кэшем процессора: сцена после записи кадра читает его обратно (CRC32C), а чтение некэшируемой
        // памяти в разы медленнее — кадр 4096×3072 не успевал за 30 к/с.
        let mut buffer = HostBuffer::new_for_cpu_reads(&context, gpu_bytes as u64, HostBufferUsage::ReadOnlyStorage)
            .map_err(|error| failed(error.to_string()))?;
        let DescriptorResource::ReadOnlyBuffer {
            buffer: handle,
            range_bytes,
        } = buffer.binding()
        else {
            return Err(failed(
                "буфер ReadOnlyStorage дал не привязку только для чтения".to_owned(),
            ));
        };
        // Адрес отображения постоянен и не совпадает с адресом другой живой памяти: он и служит ручкой кадра.
        let mapped = buffer.mapped_bytes_mut().map_err(|error| failed(error.to_string()))?;
        let address = NonNull::from(mapped).cast::<c_void>();
        let allocation = Arc::new(FrameAllocation {
            layout,
            source: MosaicSource::PackedRaw10 {
                buffer: handle,
                size_bytes: range_bytes,
                row_stride_bytes: layout.row_stride_bytes,
                width: layout.width,
                height: layout.height,
                // Буфер всегда принадлежит нашей очереди: передачи от чужого владельца, как у телефона, здесь нет.
                acquire: BufferAcquire::AlreadyOwned,
                release: ReleaseTarget::KeepOwned,
            },
            parked: Mutex::new(None),
        });
        self.registry
            .register(address.as_ptr() as usize, Arc::clone(&allocation));
        Ok(Box::new(GpuFrameBuffer {
            buffer: Some(buffer),
            address,
            registry: self.registry.clone(),
            allocation,
        }))
    }
}

/// Раскладка годится для упакованного RAW10: ширина кратна группе, строка вмещает ширину, кадр — все строки.
fn check_layout(layout: FrameMemoryLayout) -> Result<(), String> {
    let width = u64::from(layout.width);
    let height = u64::from(layout.height);
    let stride = u64::from(layout.row_stride_bytes);
    if width == 0 || height == 0 || width % RAW10_GROUP_PIXELS != 0 {
        return Err(format!(
            "кадр {}x{} не годится для RAW10: ширина кратна {RAW10_GROUP_PIXELS}, стороны не нулевые",
            layout.width, layout.height
        ));
    }
    let row_bytes = width / RAW10_GROUP_PIXELS * RAW10_GROUP_BYTES;
    // Последней строке хвост шага не нужен.
    let needed = stride * (height - 1) + row_bytes;
    if stride < row_bytes || (layout.frame_bytes as u64) < needed {
        return Err(format!(
            "кадр {}x{} требует строку не короче {row_bytes} и {needed} байт, а дано {stride} и {}",
            layout.width, layout.height, layout.frame_bytes
        ));
    }
    Ok(())
}

/// Буфер кадра в руках источника.
struct GpuFrameBuffer {
    /// `Some` всю жизнь буфера; забирается только в `Drop`.
    buffer: Option<HostBuffer>,
    address: NonNull<c_void>,
    registry: FrameRegistry,
    allocation: Arc<FrameAllocation>,
}

// SAFETY: `address` — только число-ручка (никто по нему не читает и не пишет), остальные поля `Send`.
unsafe impl Send for GpuFrameBuffer {}

impl FrameBuffer for GpuFrameBuffer {
    fn handle(&self) -> BorrowedHardwareBuffer<'_> {
        // SAFETY: настольный «буфер камеры» — непрозрачная ручка: импортёр ПК ищет по адресу выделение в реестре и
        // не разыменовывает указатель. Адрес — отображение памяти, живущее не меньше `self`.
        unsafe { BorrowedHardwareBuffer::from_raw(self.address) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        let frame_bytes = self.allocation.layout.frame_bytes;
        match self.buffer.as_mut().map(HostBuffer::mapped_bytes_mut) {
            // Хвост округления до слова шейдера источнику не виден: он пишет ровно кадр раскладки.
            Some(Ok(bytes)) => &mut bytes[..frame_bytes],
            // Недостижимо (буфер есть всю жизнь и он нужного вида); пустой срез источник не примет за кадр, а
            // `commit` назовёт причину.
            _ => &mut [],
        }
    }

    fn commit(&mut self) -> Result<(), FrameMemoryError> {
        // Память когерентная: записи процессора видны сабмиту, который будет после них. Отдельной отправки нет.
        match self.buffer {
            Some(_) => Ok(()),
            None => Err(FrameMemoryError::Unavailable {
                reason: "буфер кадра уже уничтожен".to_owned(),
            }),
        }
    }
}

impl Drop for GpuFrameBuffer {
    fn drop(&mut self) {
        self.registry.unregister(self.address.as_ptr() as usize);
        // Память переезжает в выделение: если импортёр его ещё держит, она доживёт до конца его сабмитов.
        *self.allocation.parked.lock().unwrap_or_else(PoisonError::into_inner) = self.buffer.take();
    }
}

/// Импорт, нужный сабмитам: выделение и последняя серия, читавшая его.
struct LiveImport {
    allocation: Arc<FrameAllocation>,
    last_submission: SubmissionSerial,
}

/// Импортёр кадров ПК: кадр потока → буфер видеокарты с теми же байтами.
pub struct PackedRawImporter {
    registry: FrameRegistry,
    imports: HashMap<usize, LiveImport>,
    counters: ImportCacheCounters,
}

impl PackedRawImporter {
    /// Импортёр над общим реестром буферов.
    pub fn new(registry: FrameRegistry) -> Self {
        Self {
            registry,
            imports: HashMap::new(),
            counters: ImportCacheCounters::default(),
        }
    }
}

impl CameraFrameImporter for PackedRawImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let address = lease.hardware_buffer().as_ptr().as_ptr() as usize;
        // Свой импорт главнее реестра: пока он держит память, другого буфера по этому адресу быть не может.
        let allocation = match self.imports.get(&address) {
            Some(import) => {
                self.counters.hits += 1;
                Arc::clone(&import.allocation)
            }
            None => {
                self.counters.misses += 1;
                self.registry.find(address).ok_or_else(|| {
                    CameraImportError::Platform(format!(
                        "кадр {:?} пришёл без буфера настольной сборки",
                        lease.passport().sequence
                    ))
                })?
            }
        };
        check_passport(lease, allocation.layout)?;
        let source = allocation.source;
        self.imports.insert(
            address,
            LiveImport {
                allocation,
                last_submission: submission,
            },
        );
        Ok(source)
    }

    fn retire_completed(&mut self, completed: SubmissionSerial) {
        self.imports.retain(|_, import| import.last_submission.0 > completed.0);
    }

    fn release_all_imports_gpu_idle(&mut self) {
        self.imports.clear();
    }

    fn imports_alive(&self) -> usize {
        self.imports.len()
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

/// Паспорт кадра и раскладка буфера говорят об одном и том же: иначе шейдер читал бы чужие строки.
fn check_passport(lease: &RawFrameLease, layout: FrameMemoryLayout) -> Result<(), CameraImportError> {
    let stream = &lease.passport().stream;
    let size = stream.buffer_size;
    if stream.raw_format != RawFormat::Raw10 || size.width != layout.width || size.height != layout.height {
        return Err(CameraImportError::Layout(format!(
            "кадр по паспорту {} {}x{}, а буфер — raw10 {}x{}",
            stream.raw_format.name(),
            size.width,
            size.height,
            layout.width,
            layout.height
        )));
    }
    Ok(())
}

/// Фабрика импортёра для рендера: видоискатель, снимок и вторая камера получают свои импортёры над одним реестром.
pub fn packed_raw_importer_factory(registry: FrameRegistry) -> CameraImporterFactory {
    Box::new(move |_context| Ok(Box::new(PackedRawImporter::new(registry.clone()))))
}

#[cfg(test)]
#[path = "frame_memory_tests.rs"]
mod tests;
