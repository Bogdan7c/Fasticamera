//! Сторона потока рендера у кадров-эталонов (FR124): приёмные буферы, копия в сабмите шага, выдача после fence.
//!
//! Инварианты:
//! * буфер не переиспользуется, пока жива копия, летящая на видеокарте, или выданные приёмнику пиксели
//!   (свободен тот, на который не ссылается никто, кроме пула);
//! * поток рендера не ждёт: нет свободного буфера — эталон пропущен и назван приёмнику;
//! * без открытой заявки — ни памяти, ни команд; проверка стоит одно атомарное чтение.

use std::num::NonZeroUsize;
use std::sync::Arc;

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::storage_image::{StorageImage, StorageImageFormat};

use crate::reference_frames::schedule::ReferenceSchedule;
use crate::reference_frames::{
    ReferenceColor, ReferenceImage, ReferenceKey, ReferencePixelFormat, ReferencePixels, ReferenceRequest,
    ReferenceSink, ReferenceSkip, SharedReferenceExchange,
};

const LOG_TARGET: &str = "fasticamera::render::reference_frames";

/// Открытая заявка и её буферы.
struct ActiveOrder {
    schedule: ReferenceSchedule,
    buffers: NonZeroUsize,
    sink: Arc<dyn ReferenceSink>,
    /// Буферы размером с картинку цепочки; пересоздаются, только если размер картинки сменился.
    pool: Vec<Arc<HostBuffer>>,
    pool_bytes: u64,
    /// Почему буферы не выделились: повторять выделение на каждом кадре незачем.
    allocation_failure: Option<String>,
}

/// Копия, записанная в командный буфер слота и ещё не подтверждённая его fence.
struct InFlightCopy {
    slot: usize,
    image: ReferenceImage,
    buffer: Arc<HostBuffer>,
    sink: Arc<dyn ReferenceSink>,
}

/// Владелец эталонов на потоке рендера.
pub(in crate::vulkan_backend::camera) struct ReferenceCapture {
    exchange: Option<SharedReferenceExchange>,
    seen_generation: u64,
    order: Option<ActiveOrder>,
    in_flight: Vec<InFlightCopy>,
}

impl ReferenceCapture {
    pub(in crate::vulkan_backend::camera) fn new(exchange: Option<SharedReferenceExchange>) -> Self {
        Self {
            exchange,
            seen_generation: 0,
            order: None,
            in_flight: Vec::new(),
        }
    }

    /// Кадр границы сцены: от него считаются сроки эталонов.
    pub(in crate::vulkan_backend::camera) fn note_scene_start(&mut self, sensor_ns: i64) {
        self.follow_exchange();
        if let Some(order) = self.order.as_mut() {
            order.schedule.note_scene_start(sensor_ns);
        }
        self.remember_schedule();
    }

    /// Шаг видео слота `slot` записал проход кадра `key`, и экран его показывает; `picture` — картинка цепочки
    /// именно с этим кадром и её цвет (`None` — в картинке не он). Настал срок — дописывает копию в
    /// `command_buffer`; копировать нечего — срок назван пропуском.
    pub(in crate::vulkan_backend::camera) fn record(
        &mut self,
        context: &GpuContext,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        key: ReferenceKey,
        picture: Option<(&StorageImage, ReferenceColor)>,
    ) {
        self.follow_exchange();
        let Some(order) = self.order.as_mut() else {
            return;
        };
        // Буферы — на первом же шаге после открытия, то есть до границы сцены, а не на первом эталоне.
        if let Some((image, _)) = picture {
            order.ensure_pool(context, image.size_bytes());
        }
        order.schedule.begin_if_inherited(key.sensor_ns);
        if !order.schedule.is_due(key.sensor_ns) {
            return;
        }
        order.schedule.consume(key.sensor_ns);
        match picture {
            None => order.sink.skipped(key, ReferenceSkip::NoPicture),
            Some((image, color)) => match order.record_copy(command_buffer, image) {
                Ok(buffer) => {
                    order.sink.copy_started(key);
                    self.in_flight.push(InFlightCopy {
                        slot,
                        image: ReferenceImage {
                            key,
                            width: image.extent().width,
                            height: image.extent().height,
                            format: pixel_format(image.format()),
                            color,
                        },
                        buffer,
                        sink: Arc::clone(&order.sink),
                    });
                }
                Err(reason) => order.sink.skipped(key, reason),
            },
        }
        self.remember_schedule();
    }

    /// Экран прячет кадр `key`: настал на нём срок — эталон ждёт показанного кадра, приёмник об этом знает.
    pub(in crate::vulkan_backend::camera) fn note_hidden(&mut self, key: ReferenceKey) {
        self.follow_exchange();
        if let Some(order) = self.order.as_ref()
            && order.schedule.is_due(key.sensor_ns)
        {
            order.sink.deadline_waiting(key);
        }
    }

    /// Видеопуть снят: картинок не будет, буферы отпускаются, даже если заявка ещё открыта (следующий шаг выделит
    /// их заново). Занятые летящей копией или приёмником доживают по своим ссылкам — ждать нечего.
    pub(in crate::vulkan_backend::camera) fn release_pool(&mut self) {
        self.follow_exchange();
        if let Some(order) = self.order.as_mut() {
            order.pool.clear();
            order.pool_bytes = 0;
            order.allocation_failure = None;
        }
    }

    /// Сколько байт приёмных буферов держит открытая заявка.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend::camera) fn buffer_bytes(&self) -> u64 {
        self.order
            .as_ref()
            .map_or(0, |order| order.pool.len() as u64 * order.pool_bytes)
    }

    /// Сабмит шага слота не принят: записанная в нём копия не исполнится.
    pub(in crate::vulkan_backend::camera) fn discard_unsubmitted(&mut self, slot: usize) {
        self.in_flight.retain(|copy| {
            if copy.slot != slot {
                return true;
            }
            copy.lost("сабмит шага с копией не принят");
            false
        });
    }

    /// Fence слота пройден: копия этого слота (если была) готова.
    pub(in crate::vulkan_backend::camera) fn collect(&mut self, slot: usize) {
        let mut index = 0;
        while index < self.in_flight.len() {
            if self.in_flight[index].slot == slot {
                self.in_flight.remove(index).deliver();
            } else {
                index += 1;
            }
        }
    }

    /// GPU простаивает: все записанные копии готовы.
    pub(in crate::vulkan_backend::camera) fn collect_all(&mut self) {
        for copy in self.in_flight.drain(..) {
            copy.deliver();
        }
    }

    /// GPU не дождались: буферы летящих копий утекают вместе с прочими объектами, уничтожать их нельзя.
    pub(in crate::vulkan_backend::camera) fn leak_in_flight(&mut self) {
        for copy in self.in_flight.drain(..) {
            copy.lost("видеокарта не дождалась копии");
            std::mem::forget(copy.buffer);
        }
    }

    fn remember_schedule(&self) {
        if let Some(exchange) = self.exchange.as_ref()
            && let Some(point) = self.order.as_ref().and_then(|order| order.schedule.point())
        {
            exchange.remember(self.seen_generation, point);
        }
    }

    /// Подхватывает открытие и закрытие заявки. Буферы закрытой заявки освобождаются здесь; занятые копией или
    /// приёмником доживают по своим ссылкам. Зовётся шагом видео и тиком показа — без шагов память не висит.
    pub(in crate::vulkan_backend::camera) fn follow_exchange(&mut self) {
        let Some(exchange) = self.exchange.as_ref() else {
            return;
        };
        if let Some(opened) = exchange.changed_since(&mut self.seen_generation) {
            self.order = opened.map(|(request, memory)| {
                let mut order = ActiveOrder::new(request);
                order.schedule.resume(memory);
                order
            });
        }
    }
}

impl ActiveOrder {
    fn new(request: ReferenceRequest) -> Self {
        Self {
            schedule: ReferenceSchedule::new(request.selection),
            buffers: request.buffers,
            sink: request.sink,
            pool: Vec::new(),
            pool_bytes: 0,
            allocation_failure: None,
        }
    }

    fn ensure_pool(&mut self, context: &GpuContext, picture_bytes: u64) {
        if self.pool_bytes == picture_bytes {
            return;
        }
        self.pool.clear();
        self.pool_bytes = picture_bytes;
        self.allocation_failure = None;
        for _ in 0..self.buffers.get() {
            match HostBuffer::new_for_cpu_reads(context, picture_bytes, HostBufferUsage::ReadWriteStorage) {
                Ok(buffer) => self.pool.push(Arc::new(buffer)),
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, picture_bytes, "буфер эталона не выделен");
                    self.allocation_failure = Some(error.to_string());
                    break;
                }
            }
        }
    }

    /// Свободный буфер с записанной в него копией или причина, по которой эталон пропущен.
    fn record_copy(
        &self,
        command_buffer: vk::CommandBuffer,
        picture: &StorageImage,
    ) -> Result<Arc<HostBuffer>, ReferenceSkip> {
        // Ссылка только у пула — буфер никто не пишет и не читает.
        let Some(buffer) = self.pool.iter().find(|buffer| Arc::strong_count(buffer) == 1) else {
            return Err(match &self.allocation_failure {
                Some(message) if self.pool.is_empty() => ReferenceSkip::CopyFailed {
                    message: message.clone(),
                },
                _ => ReferenceSkip::BuffersBusy,
            });
        };
        picture
            .record_copy_to_host_buffer(command_buffer, ConsumerStage::Fragment, buffer)
            .map_err(|error| ReferenceSkip::CopyFailed {
                message: error.to_string(),
            })?;
        Ok(Arc::clone(buffer))
    }
}

impl InFlightCopy {
    fn deliver(self) {
        self.sink.deliver(self.image, ReferencePixels::new(self.buffer));
    }

    /// Копия не исполнится или не дождётся: приёмник узнаёт, что кадра не будет.
    fn lost(&self, message: &str) {
        self.sink.skipped(
            self.image.key,
            ReferenceSkip::CopyFailed {
                message: message.to_owned(),
            },
        );
    }
}

fn pixel_format(format: StorageImageFormat) -> ReferencePixelFormat {
    match format {
        StorageImageFormat::A2B10G10R10Unorm => ReferencePixelFormat::A2b10g10r10Unorm,
        StorageImageFormat::Rgba16Float => ReferencePixelFormat::Rgba16Float,
    }
}
