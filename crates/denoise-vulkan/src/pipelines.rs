//! Все пайплайны временного слоя создаются при создании слоя — ни один не появляется посреди сессии камеры
//! (инвариант 6 плана: компиляция пайплайна на Adreno 740 — 145–180 мс остановки).
//!
//! Набор для выбранной точности памяти: два пайплайна начала памяти (по режиму шва: «на месте» выход не пишет, «чтение
//! соседей» копирует вход в выход — specialization constant 3) + по пайплайну на каждый вариант × способ выборки
//! (способ выборки — specialization constant 2, вариант — свой шейдер). Пайплайны ВСЕХ вариантов создаются сразу:
//! `TemporalDenoiser::set_variant` меняет вариант между кадрами без компиляции. Точность выбирается при создании слоя
//! и не меняется, поэтому пайплайны другой точности не создаются (их SPIR-V вшит, слой другой точности создаёт свои).

use denoise_model::{HistorySampler, TemporalVariant};
use gpu_vulkan::compute::{BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::MosaicStageAccess;

use crate::ablation::{ShaderSet, TemporalAblation};

/// Привязки пайплайна сложения (номер = позиция; одни у всех вариантов: `temporal_noise_check.glsl`,
/// `temporal_neighbourhood_clamp.glsl`).
const FOLD_BINDINGS: [BindingKind; 9] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — плоскость кадра (вход)
    BindingKind::ReadWriteStorageBuffer, // 1 — плоскость кадра (выход)
    BindingKind::ReadOnlyStorageBuffer,  // 2 — значения памяти прошлого кадра
    BindingKind::ReadOnlyStorageBuffer,  // 3 — карта прошлого кадра
    BindingKind::ReadWriteStorageBuffer, // 4 — значения памяти этого кадра
    BindingKind::ReadWriteStorageBuffer, // 5 — карта этого кадра
    BindingKind::UniformBuffer,          // 6 — параметры кадра
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

/// Привязки пайплайна начала памяти (`temporal_restart.glsl`).
const RESTART_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — плоскость кадра (вход)
    BindingKind::ReadWriteStorageBuffer, // 1 — значения памяти этого кадра
    BindingKind::ReadWriteStorageBuffer, // 2 — карта этого кадра
    BindingKind::UniformBuffer,          // 3 — параметры кадра
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
    BindingKind::ReadWriteStorageBuffer, // 6 — плоскость кадра (выход; пишет только пайплайн «чтения соседей»)
];

/// Номера привязок сложения (для записи наборов).
pub(crate) mod fold_binding {
    pub const PLANE_IN: u32 = 0;
    pub const PLANE_OUT: u32 = 1;
    pub const MEMORY_IN: u32 = 2;
    pub const COUNT_IN: u32 = 3;
    pub const MEMORY_OUT: u32 = 4;
    pub const COUNT_OUT: u32 = 5;
    pub const FRAME: u32 = 6;
    pub const MEANING: u32 = 7;
    pub const LENS_SHADING: u32 = 8;
}

/// Номера привязок начала памяти.
pub(crate) mod restart_binding {
    pub const PLANE_IN: u32 = 0;
    pub const MEMORY_OUT: u32 = 1;
    pub const COUNT_OUT: u32 = 2;
    pub const FRAME: u32 = 3;
    pub const MEANING: u32 = 4;
    pub const LENS_SHADING: u32 = 5;
    pub const PLANE_OUT: u32 = 6;
}

/// Пайплайны одного варианта по способам выборки (индекс — [`sampler_slot`]) и их рабочая группа.
struct VariantPipelines {
    by_sampler: [ComputePipeline; 3],
    local: LocalSize,
}

/// Все пайплайны слоя.
pub(crate) struct TemporalPipelines {
    /// Начало памяти «на месте»: выход не пишется (плоскость кадра уже равна входу).
    restart_in_place: ComputePipeline,
    /// Начало памяти «чтение соседей»: вход копируется в выход целиком.
    restart_with_copy: ComputePipeline,
    noise_check: VariantPipelines,
    neighbourhood_clamp: VariantPipelines,
    /// Рабочая группа обоих пайплайнов начала памяти.
    restart_local: LocalSize,
}

/// Что пишет пайплайн начала памяти в выход (specialization constant 3 `temporal_restart.glsl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartOutput {
    /// Выход — та же плоскость, что вход: не писать.
    LeaveInPlace,
    /// Выход — другой буфер: скопировать вход.
    CopyInput,
}

impl TemporalPipelines {
    /// Число пайплайнов слоя (для проверок «ничего не создано позже»): 2 начала памяти + 2 варианта × 3 выборки.
    pub(crate) const COUNT: usize = 2 + 2 * 3;

    /// Пайплайны слоя под опыт `ablation` ([`TemporalAblation::None`] у продукта): SPIR-V — из набора опыта
    /// (`crate::ablation`), форма группы — одна на все пайплайны (32×2 ячейки у продукта). Набор шейдеров уже
    /// проверен вызывающим (`TemporalAblation::shaders`).
    pub(crate) fn new(
        context: &GpuContext,
        shaders: ShaderSet,
        frame_slots: usize,
        ablation: TemporalAblation,
    ) -> Result<Self, GpuError> {
        let (cells_x, cells_y) = ablation.cell_workgroup().cells();
        let cell_local = LocalSize::new(cells_x, cells_y)?;
        cell_local.validate_for_device(context)?;
        let ShaderSet {
            restart: restart_spirv,
            noise_check: noise_check_spirv,
            neighbourhood_clamp: clamp_spirv,
        } = shaders;
        let restart = |output: RestartOutput| {
            let words = match output {
                RestartOutput::LeaveInPlace => 0,
                RestartOutput::CopyInput => 1,
            };
            create(
                context,
                "denoise-temporal-restart",
                restart_spirv,
                &RESTART_BINDINGS,
                cell_local,
                &[SpecializationConstant {
                    constant_id: 3,
                    value: words,
                }],
                frame_slots,
            )
        };
        Ok(Self {
            restart_in_place: restart(RestartOutput::LeaveInPlace)?,
            restart_with_copy: restart(RestartOutput::CopyInput)?,
            noise_check: VariantPipelines::new(
                context,
                "denoise-temporal-noise-check",
                noise_check_spirv,
                cell_local,
                frame_slots,
            )?,
            neighbourhood_clamp: VariantPipelines::new(
                context,
                "denoise-temporal-neighbourhood-clamp",
                clamp_spirv,
                cell_local,
                frame_slots,
            )?,
            restart_local: cell_local,
        })
    }

    /// Рабочая группа пайплайнов начала памяти.
    pub(crate) fn restart_local(&self) -> LocalSize {
        self.restart_local
    }

    /// Рабочая группа пайплайнов сложения варианта `variant`.
    pub(crate) fn fold_local(&self, variant: &TemporalVariant) -> LocalSize {
        match variant {
            TemporalVariant::NoiseModelCheck(_) => self.noise_check.local,
            TemporalVariant::NeighbourhoodClamp(_) => self.neighbourhood_clamp.local,
        }
    }

    /// Пайплайн начала памяти под режим шва `access`.
    pub(crate) fn restart_mut(&mut self, access: MosaicStageAccess) -> &mut ComputePipeline {
        match access {
            MosaicStageAccess::InPlace => &mut self.restart_in_place,
            MosaicStageAccess::ReadNeighbours => &mut self.restart_with_copy,
        }
    }

    pub(crate) fn restart(&self, access: MosaicStageAccess) -> &ComputePipeline {
        match access {
            MosaicStageAccess::InPlace => &self.restart_in_place,
            MosaicStageAccess::ReadNeighbours => &self.restart_with_copy,
        }
    }

    /// Пайплайн сложения варианта `variant` со способом выборки `sampler`.
    pub(crate) fn fold_mut(&mut self, variant: &TemporalVariant, sampler: HistorySampler) -> &mut ComputePipeline {
        match variant {
            TemporalVariant::NoiseModelCheck(_) => &mut self.noise_check.by_sampler[sampler_slot(sampler)],
            TemporalVariant::NeighbourhoodClamp(_) => &mut self.neighbourhood_clamp.by_sampler[sampler_slot(sampler)],
        }
    }

    pub(crate) fn fold(&self, variant: &TemporalVariant, sampler: HistorySampler) -> &ComputePipeline {
        match variant {
            TemporalVariant::NoiseModelCheck(_) => &self.noise_check.by_sampler[sampler_slot(sampler)],
            TemporalVariant::NeighbourhoodClamp(_) => &self.neighbourhood_clamp.by_sampler[sampler_slot(sampler)],
        }
    }

    /// Fence слота сигнален: освободить набор слота у КАЖДОГО пайплайна (освобождение слота, который пайплайн не
    /// привязывал, — пустая операция у кольца наборов).
    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.restart_in_place.release_slot_after_fence(frame_slot)?;
        self.restart_with_copy.release_slot_after_fence(frame_slot)?;
        for pipeline in self
            .noise_check
            .by_sampler
            .iter()
            .chain(&self.neighbourhood_clamp.by_sampler)
        {
            pipeline.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }
}

impl VariantPipelines {
    /// Пайплайны шейдера варианта `spirv` для всех трёх способов выборки.
    fn new(
        context: &GpuContext,
        label: &'static str,
        spirv: &[u8],
        local: LocalSize,
        frame_slots: usize,
    ) -> Result<Self, GpuError> {
        let [nearest, bilinear, catmull_rom] = [
            HistorySampler::Nearest,
            HistorySampler::Bilinear,
            HistorySampler::CatmullRom,
        ]
        .map(|sampler| {
            create(
                context,
                label,
                spirv,
                &FOLD_BINDINGS,
                local,
                &[SpecializationConstant {
                    constant_id: 2,
                    // Индекс 0…2 — точное u32.
                    value: sampler_slot(sampler) as u32,
                }],
                frame_slots,
            )
        });
        Ok(Self {
            by_sampler: [nearest?, bilinear?, catmull_rom?],
            local,
        })
    }
}

/// Индекс способа выборки в массивах пайплайнов и значение specialization constant 2 шейдера.
fn sampler_slot(sampler: HistorySampler) -> usize {
    match sampler {
        HistorySampler::Nearest => 0,
        HistorySampler::Bilinear => 1,
        HistorySampler::CatmullRom => 2,
    }
}

/// Пайплайн с размером группы `local` (константы 0, 1) и своими константами специализации `extra`.
fn create(
    context: &GpuContext,
    label: &'static str,
    spirv: &[u8],
    bindings: &[BindingKind],
    local: LocalSize,
    extra: &[SpecializationConstant],
    frame_slots: usize,
) -> Result<ComputePipeline, GpuError> {
    let mut specialization = vec![
        SpecializationConstant {
            constant_id: 0,
            value: local.x.get(),
        },
        SpecializationConstant {
            constant_id: 1,
            value: local.y.get(),
        },
    ];
    specialization.extend_from_slice(extra);
    ComputePipeline::new(
        context,
        &ComputePipelineDesc {
            label,
            spirv,
            bindings,
            push_constant_bytes: 0,
            specialization: &specialization,
            frame_slots,
        },
    )
}

/// Размер сетки dispatch в группах для `cells` ячеек.
pub(crate) fn groups_for(cells: (u32, u32), local: LocalSize) -> gpu_vulkan::compute::WorkgroupCount {
    gpu_vulkan::compute::WorkgroupCount::covering(cells.0, cells.1, local)
}
