//! Сборка картинки окна на GPU: шторка, увеличение, «вписать», бок о бок — и чтение результата на CPU.
//!
//! # Границы
//! * [`Composer`] владеет пайплайном показа и выходным буфером (память хоста). Геометрию («какой пиксель окна —
//!   какой пиксель кадра») решает чистый `view::Placement`; шейдер `shaders/compose.comp` повторяет его формулы,
//!   а курсор спрашивает у `Placement::hit`, поэтому картинка и курсор не расходятся.
//! * Вид меняется только push-константами: пайплайн создаётся один раз, шейдеры не пересобираются.
//!
//! # Как источники становятся читаемыми
//! Выход ISP продукта (`OffscreenFrameSink` с `reader: ConsumerStage::Compute`, `ViewfinderImage`, записанный
//! для чтения в compute) после `finish_frame` уже лежит в раскладке `SHADER_READ_ONLY_OPTIMAL`, а запись compute
//! сделана видимой compute-стадии (барьер ставит `StorageImage::record_compute_write_to_sampled_read`). Поэтому
//! compose в ТОМ ЖЕ командном буфере сразу после производителей никаких барьеров по источникам не пишет. Чтобы
//! это не осталось устной договорённостью, [`ComposeSource::new`] требует последнее использование картинки
//! (`StorageImagePreviousUse`) и отвергает всё, кроме `SampledRead(Compute)`: картинка в другой раскладке
//! дала бы ошибку validation или мусор.
//!
//! # Один кадр в полёте
//! [`Composer::record`] → сабмит вызывающего → [`Composer::take_frame`] с доказательством завершения. Пока кадр не
//! забран, новый `record` — [`ComposeError::FrameInFlight`]. Это же гарантирует, что рост выходного буфера
//! (при увеличении окна) происходит, только когда ни одна отправленная работа его не использует.
//!
//! # Пробник
//! Значения под курсором читает та же dispatch-нить (0, 0) шейдера в начало выходного буфера, в полной точности
//! (`vec4` на сторону). Пиксель кадра выбирает CPU (`Placement::hit`, f64) и передаёт в push-константах — расхождения
//! f32 шейдера и f64 курсора на границах пикселей исключены.

use std::marker::PhantomData;

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, DescriptorResource, LocalSize,
    SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::one_shot_queue::CompletedWork;
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};

use crate::engine::api::Picture;
use crate::view::{PixelExtent, Placement};

/// Не больше стольких отсчётов на ось в окне усреднения при `scale < 1` (цена «вписать» кадра 12 Мп ограничена
/// 8 × 8 = 64 чтениями на пиксель окна; остальные отсчёты берутся равномерным шагом).
pub const MAX_FOOTPRINT_SAMPLES_PER_AXIS: u32 = 8;
/// Фон вне кадра: нейтральный тёмно-серый, байт на канал (#1C1C1C).
pub const BACKGROUND_BYTE: u8 = 28;

/// Размер рабочей группы по каждой оси (`local_size_x_id`/`local_size_y_id`).
const LOCAL_SIZE_AXIS: u32 = 8;
const SPEC_LOCAL_X: u32 = 0;
const SPEC_LOCAL_Y: u32 = 1;
const SPEC_MAX_FOOTPRINT_SAMPLES: u32 = 2;
const SPEC_BACKGROUND_BYTE: u32 = 3;

/// Выходной буфер начинается областью пробника: два `vec4` (левая и правая сторона), затем пиксели.
const PROBE_REGION_BYTES: u64 = 32;
/// Байт на пиксель выходной картинки (RGBA8).
const BYTES_PER_PIXEL: u64 = 4;

// Шейдер пишет слова `packUnorm4x8` (R — младший байт); побайтовое чтение как RGBA верно только на little-endian.
const _: () = assert!(
    cfg!(target_endian = "little"),
    "compose читает слова шейдера как RGBA побайтно"
);

/// Привязки набора (`set = 0`): источники и выходной буфер.
const BINDINGS: [BindingKind; 3] = [
    BindingKind::SampledImage,
    BindingKind::SampledImage,
    BindingKind::ReadWriteStorageBuffer,
];
const BINDING_LEFT: u32 = 0;
const BINDING_RIGHT: u32 = 1;
const BINDING_OUTPUT: u32 = 2;

/// Блоки шейдеров этого крейта (других потребителей blobs пока нет).
#[cfg_attr(not(test), allow(dead_code, reason = "тестовая заливка нужна только тестам"))]
mod blobs {
    include!(concat!(env!("OUT_DIR"), "/shader_blobs.rs"));
}

/// Ошибки сборки картинки окна.
#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    /// Ошибка GPU (создание пайплайна и буфера, привязки, dispatch, чтение).
    #[error("GPU: {0}")]
    Gpu(#[from] GpuError),
    /// Запрос не согласован сам с собой (размеры, раскладка источника).
    #[error("неверный запрос сборки: {what}")]
    InvalidRequest {
        /// Что именно не так.
        what: String,
    },
    /// `take_frame` без записанного кадра.
    #[error("нечего забирать: кадр не записан")]
    NothingRecorded,
    /// `record` при ещё не забранном кадре.
    #[error("предыдущий кадр сборки ещё не забран")]
    FrameInFlight,
}

/// Читаемая картинка одной стороны и размер её СОДЕРЖИМОГО (картинка может быть больше: запас под увеличение).
#[derive(Clone, Copy)]
pub struct ComposeSource<'a> {
    resource: DescriptorResource,
    content: PixelExtent,
    /// Источник заимствует картинку: пока жив запрос, картинку не уничтожить.
    _image: PhantomData<&'a StorageImage>,
}

impl<'a> ComposeSource<'a> {
    /// Источник из картинки; `content` — левый верхний прямоугольник с настоящим кадром (для выхода V4 — вся
    /// картинка, для `ViewfinderImage` — `content_extent()`); `last_use` — её последнее использование
    /// (`OffscreenFrameSink::last_use`, `ViewfinderImage::current_use`): обязано быть
    /// `SampledRead(ConsumerStage::Compute)`, то есть производитель отдал картинку на чтение в compute.
    pub fn new(
        image: &'a StorageImage,
        content: PixelExtent,
        last_use: StorageImagePreviousUse,
    ) -> Result<Self, ComposeError> {
        let capacity = image.extent();
        if content.width == 0
            || content.height == 0
            || content.width > capacity.width
            || content.height > capacity.height
        {
            return Err(ComposeError::InvalidRequest {
                what: format!(
                    "содержимое {}x{} не помещается в картинку {}x{}",
                    content.width, content.height, capacity.width, capacity.height
                ),
            });
        }
        if last_use != StorageImagePreviousUse::SampledRead(ConsumerStage::Compute) {
            return Err(ComposeError::InvalidRequest {
                what: format!("источник не отдан на чтение в compute (последнее использование: {last_use:?})"),
            });
        }
        Ok(Self {
            resource: image.read_only_binding(),
            content,
            _image: PhantomData,
        })
    }

    /// Размер содержимого.
    pub fn content(&self) -> PixelExtent {
        self.content
    }
}

/// Что собрать.
pub struct ComposeRequest<'a> {
    /// Раскладка кадра в окне (внутри — размер кадра).
    pub placement: &'a Placement,
    /// Размер картинки окна, физические пиксели.
    pub viewport: PixelExtent,
    /// Левая сторона.
    pub left: ComposeSource<'a>,
    /// Правая сторона (для одной стороны вызывающий передаёт ту же картинку дважды).
    pub right: ComposeSource<'a>,
    /// Пиксель окна под курсором.
    pub probe: Option<[u32; 2]>,
}

/// Значения обеих сторон в пикселе кадра под курсором (полная точность, после кривой экрана).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeTexels {
    /// Пиксель кадра.
    pub frame_pixel: [u32; 2],
    /// Левая сторона, RGB.
    pub left_rgb: [f32; 3],
    /// Правая сторона, RGB.
    pub right_rgb: [f32; 3],
}

/// Собранный кадр.
#[derive(Debug, Clone, PartialEq)]
pub struct ComposedFrame {
    /// Картинка окна.
    pub picture: Picture,
    /// Значения под курсором (`None` — курсора нет или он вне кадра).
    pub probe: Option<ProbeTexels>,
}

/// Порядок и имена полей push-констант в шейдере (`ComposeParameters`): проверяются тестом против GLSL.
const HEADER_FIELDS: [&str; 8] = [
    "viewport_width",
    "viewport_height",
    "frame_width",
    "frame_height",
    "shutter_x",
    "flags",
    "probe_x",
    "probe_y",
];
/// Поля панели в шейдере (`PanelParameters`), по порядку.
const PANEL_FIELDS: [&str; 6] = ["left", "width", "side", "scale", "center_x", "center_y"];
const PANEL_COUNT: usize = 2;
const FLAG_SHUTTER: u32 = 1;
const FLAG_PROBE: u32 = 2;
/// Сдвиг поля поворота в слове флагов: биты 2–3 — четверти оборота показа по часовой (`Rotation::quarter_turns`).
const ROTATION_SHIFT: u32 = 2;
/// Размер push-констант: 32-битные слова заголовка и панелей.
const PUSH_CONSTANT_BYTES: usize = (HEADER_FIELDS.len() + PANEL_FIELDS.len() * PANEL_COUNT) * 4;

/// Push-константы, собранные из запроса.
#[derive(Debug, Clone, PartialEq)]
struct PushWords(Vec<u32>);

impl PushWords {
    /// Раскладывает запрос по словам: сначала заголовок, затем две панели (неиспользуемая — нули, `width = 0`).
    fn from_request(request: &ComposeRequest<'_>, probe_pixel: Option<[u32; 2]>) -> Self {
        let placement = request.placement;
        let mut flags = 0;
        if placement.shutter_x.is_some() {
            flags |= FLAG_SHUTTER;
        }
        if probe_pixel.is_some() {
            flags |= FLAG_PROBE;
        }
        // Поворот общий для всех панелей раскладки (он часть вида).
        let rotation = placement
            .panels
            .iter()
            .flatten()
            .next()
            .map_or(0, |panel| panel.rotation.quarter_turns());
        flags |= rotation << ROTATION_SHIFT;
        let [probe_x, probe_y] = probe_pixel.unwrap_or([0, 0]);
        let mut words = vec![
            request.viewport.width,
            request.viewport.height,
            placement.frame.width,
            placement.frame.height,
            placement.shutter_x.unwrap_or(0),
            flags,
            probe_x,
            probe_y,
        ];
        for panel in placement.panels {
            match panel {
                Some(panel) => words.extend([
                    panel.left,
                    panel.width,
                    // Для шторки сторону решает граница в шейдере; здесь — сторона панели.
                    match panel.side {
                        crate::view::Side::Left => 0,
                        crate::view::Side::Right => 1,
                    },
                    // f64 → f32: масштаб и центр вида на GPU считаются в f32 (запас точности для кадра ≤ 16 Мп).
                    (panel.scale as f32).to_bits(),
                    (panel.center[0] as f32).to_bits(),
                    (panel.center[1] as f32).to_bits(),
                ]),
                None => words.extend([0; PANEL_FIELDS.len()]),
            }
        }
        Self(words)
    }

    fn to_bytes(&self) -> Vec<u8> {
        self.0.iter().flat_map(|word| word.to_ne_bytes()).collect()
    }
}

/// Записанный, но ещё не забранный кадр.
struct PendingFrame {
    viewport: PixelExtent,
    probe_pixel: Option<[u32; 2]>,
}

/// Сборщик картинки окна (см. модуль).
pub struct Composer {
    context: GpuContext,
    pipeline: ComputePipeline,
    local: LocalSize,
    /// Выходной буфер: растёт вместе с окном, не уменьшается.
    output: HostBuffer,
    pending: Option<PendingFrame>,
}

/// Номер слота набора дескрипторов (слот один: кадр в полёте один).
const FRAME_SLOT: usize = 0;

impl Composer {
    /// Создаёт пайплайн и небольшой выходной буфер.
    pub fn new(context: &GpuContext) -> Result<Self, ComposeError> {
        let local = LocalSize::new(LOCAL_SIZE_AXIS, LOCAL_SIZE_AXIS)?;
        local.validate_for_device(context)?;
        let specialization = [
            SpecializationConstant {
                constant_id: SPEC_LOCAL_X,
                value: local.x.get(),
            },
            SpecializationConstant {
                constant_id: SPEC_LOCAL_Y,
                value: local.y.get(),
            },
            SpecializationConstant {
                constant_id: SPEC_MAX_FOOTPRINT_SAMPLES,
                value: MAX_FOOTPRINT_SAMPLES_PER_AXIS,
            },
            SpecializationConstant {
                constant_id: SPEC_BACKGROUND_BYTE,
                value: u32::from(BACKGROUND_BYTE),
            },
        ];
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-compose",
                spirv: blobs::COMPOSE_COMP,
                bindings: &BINDINGS,
                push_constant_bytes: PUSH_CONSTANT_BYTES as u32,
                specialization: &specialization,
                frame_slots: 1,
            },
        )?;
        let output = HostBuffer::new_for_cpu_reads(
            context,
            output_bytes(PixelExtent { width: 1, height: 1 }),
            HostBufferUsage::ReadWriteStorage,
        )?;
        Ok(Self {
            context: context.clone(),
            pipeline,
            local,
            output,
            pending: None,
        })
    }

    /// Записывает dispatch сборки и барьер «запись шейдера → чтение хоста» в `command_buffer`.
    ///
    /// Контракт: источники отданы производителями на чтение в compute (см. [`ComposeSource::new`]); командный
    /// буфер потом отправляется, а его завершение приводит к [`Self::take_frame`]. Все проверки идут до записи
    /// команд: при ошибке буфер не тронут (кроме роста выходного буфера, который безопасен — кадра в полёте нет).
    pub fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        request: &ComposeRequest<'_>,
    ) -> Result<(), ComposeError> {
        if self.pending.is_some() {
            return Err(ComposeError::FrameInFlight);
        }
        validate_request(request)?;
        let probe_pixel = request
            .probe
            .and_then(|[x, y]| request.placement.hit(x, y))
            .map(|hit| hit.frame_pixel);
        self.ensure_output_capacity(request.viewport)?;
        self.pipeline.bind(
            FRAME_SLOT,
            &[
                BindingWrite {
                    binding: BINDING_LEFT,
                    resource: request.left.resource,
                },
                BindingWrite {
                    binding: BINDING_RIGHT,
                    resource: request.right.resource,
                },
                BindingWrite {
                    binding: BINDING_OUTPUT,
                    resource: self.output.binding(),
                },
            ],
        )?;
        let push = PushWords::from_request(request, probe_pixel).to_bytes();
        let groups = WorkgroupCount::covering(request.viewport.width, request.viewport.height, self.local);
        self.pipeline
            .record_dispatch(command_buffer, FRAME_SLOT, &push, groups)?;
        self.output.record_compute_write_to_host_read(command_buffer);
        self.pending = Some(PendingFrame {
            viewport: request.viewport,
            probe_pixel,
        });
        Ok(())
    }

    /// Забирает собранный кадр после завершения сабмита.
    ///
    /// `proof` — доказательство завершения (`OneShotSubmitter::poll`): без него читать буфер, который ещё пишет
    /// GPU, нельзя. Тип не связывает его с именно этим сабмитом (буфер `HostBuffer` без отметки записи), поэтому
    /// вызывающий передаёт доказательство того сабмита, в который записал [`Self::record`].
    pub fn take_frame(&mut self, _proof: &CompletedWork, generation: u64) -> Result<ComposedFrame, ComposeError> {
        let pending = self.pending.take().ok_or(ComposeError::NothingRecorded)?;
        // Работа завершена: набор слота снова можно переписывать.
        self.pipeline.release_slot_after_fence(FRAME_SLOT)?;
        let pixel_bytes =
            usize::try_from(u64::from(pending.viewport.width) * u64::from(pending.viewport.height) * BYTES_PER_PIXEL)
                .map_err(|_| ComposeError::InvalidRequest {
                what: "картинка окна не помещается в адресное пространство".to_owned(),
            })?;
        let rgba8 = self.output.read_bytes(PROBE_REGION_BYTES, pixel_bytes)?;
        let probe = match pending.probe_pixel {
            Some(frame_pixel) => {
                let raw = self.output.read_bytes(0, PROBE_REGION_BYTES as usize)?;
                let float = |index: usize| {
                    f32::from_ne_bytes([
                        raw[4 * index],
                        raw[4 * index + 1],
                        raw[4 * index + 2],
                        raw[4 * index + 3],
                    ])
                };
                Some(ProbeTexels {
                    frame_pixel,
                    left_rgb: [float(0), float(1), float(2)],
                    right_rgb: [float(4), float(5), float(6)],
                })
            }
            None => None,
        };
        Ok(ComposedFrame {
            picture: Picture {
                extent: pending.viewport,
                rgba8,
                generation,
            },
            probe,
        })
    }

    /// Отказ от записанного кадра, который так и не был отправлен (сбой сабмита): освобождает сборщик.
    /// Контракт: командный буфер с этим `record` никогда не исполнится.
    pub fn abandon_unsubmitted(&mut self) -> Result<(), ComposeError> {
        if self.pending.take().is_some() {
            self.pipeline.release_slot_after_fence(FRAME_SLOT)?;
        }
        Ok(())
    }

    /// Есть ли записанный и не забранный кадр.
    pub fn has_pending_frame(&self) -> bool {
        self.pending.is_some()
    }

    /// Выходной буфер растёт, когда окно выросло. Звать можно только без кадра в полёте (проверено в `record`).
    fn ensure_output_capacity(&mut self, viewport: PixelExtent) -> Result<(), ComposeError> {
        let required = output_bytes(viewport);
        if self.output.size_bytes() < required {
            self.output = HostBuffer::new_for_cpu_reads(&self.context, required, HostBufferUsage::ReadWriteStorage)?;
        }
        Ok(())
    }
}

/// Размер выходного буфера для окна: область пробника + пиксели.
fn output_bytes(viewport: PixelExtent) -> u64 {
    PROBE_REGION_BYTES + u64::from(viewport.width) * u64::from(viewport.height) * BYTES_PER_PIXEL
}

/// Согласованность запроса: размеры источников и панелей.
fn validate_request(request: &ComposeRequest<'_>) -> Result<(), ComposeError> {
    let invalid = |what: String| Err(ComposeError::InvalidRequest { what });
    let viewport = request.viewport;
    if viewport.width == 0 || viewport.height == 0 {
        return invalid("окно нулевого размера".to_owned());
    }
    let frame = request.placement.frame;
    for (name, source) in [("левый", &request.left), ("правый", &request.right)] {
        if source.content != frame {
            return invalid(format!(
                "содержимое {name} источника {}x{} не равно кадру раскладки {}x{}",
                source.content.width, source.content.height, frame.width, frame.height
            ));
        }
    }
    for panel in request.placement.panels.iter().flatten() {
        if panel.left + panel.width > viewport.width || panel.height != viewport.height {
            return invalid(format!(
                "панель {}+{}x{} не помещается в окно {}x{}",
                panel.left, panel.width, panel.height, viewport.width, viewport.height
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "compose_tests.rs"]
mod tests;
