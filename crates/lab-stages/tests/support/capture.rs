//! Срез буферов шва для тестов: обёртка над стадией, которая копирует вход стадии ДО и ПОСЛЕ её прохода и выход
//! ПОСЛЕ прохода, а также запоминает, какие буферы стадия получила.
//!
//! Копия — та же учебная стадия «среднее соседей» с силой 0 (выход = вход бит-в-бит, только compute: барьеры шва
//! её покрывают). Плоскости после кадра для этого не годятся: Menon переписывает и вход, и черновик, и мозаику.

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, QualityError,
};
use lab_stages::stages::teaching_neighbour_mean::{STAGE as MEAN, STRENGTH, TeachingNeighbourMean};
use lab_stages::{LabStage, SettingsSet, StageGpuSetup, StageRegistry};

use super::{HEIGHT, WIDTH, extent};

/// Наборы дескрипторов копирующей стадии: у каждой копии кадра свой (в одном буфере команд наборы не переписываются).
const COPY_INPUT_BEFORE: usize = 0;
const COPY_INPUT_AFTER: usize = 1;
const COPY_OUTPUT_AFTER: usize = 2;
const COPY_SLOTS: usize = 3;

/// Какие буферы стадия получила в последнем кадре (ресурсы привязки сравнимы: тот же буфер — тот же хэндл).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeenPlanes {
    /// Кадр «на месте».
    InPlace { mosaic: DescriptorResource },
    /// Кадр «чтение соседей».
    ReadNeighbours {
        input: DescriptorResource,
        scratch: DescriptorResource,
        output: DescriptorResource,
    },
}

/// Срез (владеет копирующей стадией и буферами).
pub struct PlaneCapture {
    copier: TeachingNeighbourMean,
    input_before: DeviceBuffer,
    input_after: DeviceBuffer,
    output_after: DeviceBuffer,
    /// Черновик копирующей стадии: она его не трогает, но шов требует три разных буфера.
    copy_scratch: DeviceBuffer,
    seen: Option<SeenPlanes>,
}

/// Отсчёты среза после кадра.
pub struct CapturedPlanes {
    /// Вход стадии до её прохода (выход уровней).
    pub input_before: Vec<f32>,
    /// Вход стадии после её прохода.
    pub input_after: Vec<f32>,
    /// Выход стадии после её прохода (то, что прочтёт Menon).
    pub output_after: Vec<f32>,
    /// Какие буферы стадия получила.
    pub seen: SeenPlanes,
}

impl PlaneCapture {
    pub fn new(context: &GpuContext) -> Self {
        let setup = StageGpuSetup {
            context,
            extent: extent(),
            frame_slots: COPY_SLOTS,
        };
        let mut copier = TeachingNeighbourMean::new(&setup, &MEAN).unwrap();
        // Сила 0: выход = вход бит-в-бит.
        let mut settings = SettingsSet::defaults(&StageRegistry::builtin());
        settings.set_knob(MEAN.id, STRENGTH.id, 0.0).unwrap();
        copier.apply_knobs(settings.stage(MEAN.id).unwrap().knobs());
        let plane = || DeviceBuffer::new(context, u64::from(WIDTH) * u64::from(HEIGHT) * 4).unwrap();
        Self {
            copier,
            input_before: plane(),
            input_after: plane(),
            output_after: plane(),
            copy_scratch: plane(),
            seen: None,
        }
    }

    /// Оборачивает стадию на один кадр.
    pub fn wrap<'a>(&'a mut self, context: &'a GpuContext, inner: &'a mut dyn MosaicStage) -> CapturedStage<'a> {
        self.seen = None;
        CapturedStage {
            capture: self,
            inner,
            context,
        }
    }

    /// Читает срез последнего кадра (кадр дождан) и освобождает наборы копирующей стадии.
    pub fn read(&mut self) -> CapturedPlanes {
        for slot in 0..COPY_SLOTS {
            self.copier.release_slot_after_fence(slot).unwrap();
        }
        CapturedPlanes {
            input_before: read_plane(&self.input_before),
            input_after: read_plane(&self.input_after),
            output_after: read_plane(&self.output_after),
            seen: self.seen.expect("кадр со срезом не записан"),
        }
    }

    /// Копия `source` → `target` набором `slot` (только compute).
    fn record_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        slot: usize,
        source: &DeviceBuffer,
        target: Target,
    ) -> Result<(), QualityError> {
        let target = match target {
            Target::InputBefore => &self.input_before,
            Target::InputAfter => &self.input_after,
            Target::OutputAfter => &self.output_after,
        };
        let copy_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: source,
                // Копирующая стадия черновик не трогает, но он обязан быть отдельным буфером (контракт шва).
                scratch: &self.copy_scratch,
                output: target,
            }),
            frame_slot: slot,
            ..*frame
        };
        self.copier.record(command_buffer, &copy_frame)
    }
}

#[derive(Clone, Copy)]
enum Target {
    InputBefore,
    InputAfter,
    OutputAfter,
}

/// Стадия со срезом на время одного кадра.
pub struct CapturedStage<'a> {
    capture: &'a mut PlaneCapture,
    inner: &'a mut dyn MosaicStage,
    context: &'a GpuContext,
}

impl MosaicStage for CapturedStage<'_> {
    fn access(&self) -> MosaicStageAccess {
        self.inner.access()
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.inner.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.capture.seen = Some(match frame.planes {
            MosaicStagePlanes::InPlace { mosaic } => SeenPlanes::InPlace {
                mosaic: mosaic.read_write_binding(),
            },
            MosaicStagePlanes::ReadNeighbours(planes) => SeenPlanes::ReadNeighbours {
                input: planes.input.read_write_binding(),
                scratch: planes.scratch.read_write_binding(),
                output: planes.output.read_write_binding(),
            },
        });
        let (input, output) = (frame.planes.input(), frame.planes.output());
        self.capture
            .record_copy(command_buffer, frame, COPY_INPUT_BEFORE, input, Target::InputBefore)?;
        // Копия «до» дочитала вход раньше, чем стадия начнёт писать.
        record_compute_pass_dependency(self.context, command_buffer);
        self.inner.record(command_buffer, frame)?;
        // Записи стадии видны копиям «после».
        record_compute_pass_dependency(self.context, command_buffer);
        self.capture
            .record_copy(command_buffer, frame, COPY_INPUT_AFTER, input, Target::InputAfter)?;
        self.capture
            .record_copy(command_buffer, frame, COPY_OUTPUT_AFTER, output, Target::OutputAfter)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.inner.release_slot_after_fence(frame_slot)
    }
}

/// Плоскость `f32` целиком на CPU.
pub fn read_plane(buffer: &DeviceBuffer) -> Vec<f32> {
    buffer
        .read_back_blocking()
        .unwrap()
        .chunks_exact(4)
        .map(|bytes| f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .collect()
}

/// Эталон учебной стадии на CPU: среднее одноцветных соседей 3×3 (шаг 2, только внутри кадра) с силой `strength`,
/// тот же порядок сложения, что в шейдере.
pub fn neighbour_mean(plane: &[f32], strength: f32) -> Vec<f32> {
    let (width, height) = (WIDTH as i64, HEIGHT as i64);
    let mut result = Vec::with_capacity(plane.len());
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0_f32;
            let mut count = 0_u32;
            for dy in [-2_i64, 0, 2] {
                for dx in [-2_i64, 0, 2] {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= width || ny >= height {
                        continue;
                    }
                    sum += plane[(ny * width + nx) as usize];
                    count += 1;
                }
            }
            let current = plane[(y * width + x) as usize];
            let mean = sum / count as f32;
            result.push(current + strength * (mean - current));
        }
    }
    result
}

/// Эталон учебного эха: `текущий + w · (память − текущий)`.
pub fn echoed(current: &[f32], memory: &[f32], weight: f32) -> Vec<f32> {
    current
        .iter()
        .zip(memory)
        .map(|(now, before)| now + weight * (before - now))
        .collect()
}

/// Наибольшее |Δ| двух плоскостей (не-число — бесконечное расхождение, а не пропуск).
pub fn max_abs_difference(left: &[f32], right: &[f32]) -> f32 {
    assert_eq!(left.len(), right.len());
    left.iter()
        .zip(right)
        .map(|(a, b)| {
            let difference = (a - b).abs();
            if difference.is_nan() { f32::INFINITY } else { difference }
        })
        .fold(0.0, f32::max)
}
