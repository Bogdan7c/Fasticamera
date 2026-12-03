//! Набор пространственных пайплайнов слитого шумодава (`Bilateral`/`ChromaOnlyHalfRes`, 5×5 и 3×3).

use denoise_model::FusedSpatialMode;
use gpu_vulkan::compute::{ComputePipeline, ComputePipelineDesc, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;

use super::pipelines::{SPATIAL_WG_SIZE, spatial_bindings};
use crate::shaders::blobs;

pub(crate) struct SpatialModeSet {
    pub bilateral: ComputePipeline,
    pub chroma_half: ComputePipeline,
    pub bilateral_3x3: ComputePipeline,
    pub chroma_half_3x3: ComputePipeline,
}

impl SpatialModeSet {
    pub(crate) fn new(context: &GpuContext, frame_slots: usize, plane_out: bool) -> Result<Self, GpuError> {
        let bindings = spatial_bindings(plane_out);
        let spec = [
            SpecializationConstant {
                constant_id: 0,
                value: SPATIAL_WG_SIZE,
            },
            SpecializationConstant {
                constant_id: 1,
                value: SPATIAL_WG_SIZE,
            },
        ];
        let make = |label: &'static str, spirv: &'static [u8]| -> Result<ComputePipeline, GpuError> {
            ComputePipeline::new(
                context,
                &ComputePipelineDesc {
                    label,
                    spirv,
                    bindings: &bindings,
                    push_constant_bytes: 0,
                    specialization: &spec,
                    frame_slots,
                },
            )
        };
        if plane_out {
            Ok(Self {
                bilateral: make(
                    "denoise-fused-spatial-bil-plane",
                    blobs::FUSED_SPATIAL_BILATERAL_PLANE_COMP,
                )?,
                chroma_half: make(
                    "denoise-fused-spatial-chroma-plane",
                    blobs::FUSED_SPATIAL_CHROMA_HALF_PLANE_COMP,
                )?,
                bilateral_3x3: make(
                    "denoise-fused-spatial-bil3-plane",
                    blobs::FUSED_SPATIAL_BILATERAL3X3_PLANE_COMP,
                )?,
                chroma_half_3x3: make(
                    "denoise-fused-spatial-chroma3-plane",
                    blobs::FUSED_SPATIAL_CHROMA_HALF3X3_PLANE_COMP,
                )?,
            })
        } else {
            Ok(Self {
                bilateral: make(
                    "denoise-fused-spatial-bil-cell",
                    blobs::FUSED_SPATIAL_BILATERAL_CELL_COMP,
                )?,
                chroma_half: make(
                    "denoise-fused-spatial-chroma-cell",
                    blobs::FUSED_SPATIAL_CHROMA_HALF_CELL_COMP,
                )?,
                bilateral_3x3: make(
                    "denoise-fused-spatial-bil3-cell",
                    blobs::FUSED_SPATIAL_BILATERAL3X3_CELL_COMP,
                )?,
                chroma_half_3x3: make(
                    "denoise-fused-spatial-chroma3-cell",
                    blobs::FUSED_SPATIAL_CHROMA_HALF3X3_CELL_COMP,
                )?,
            })
        }
    }

    pub fn select(&self, mode: FusedSpatialMode) -> Option<&ComputePipeline> {
        match mode {
            FusedSpatialMode::Off => None,
            FusedSpatialMode::Bilateral5x5 => Some(&self.bilateral),
            FusedSpatialMode::ChromaOnlyHalfRes => Some(&self.chroma_half),
            FusedSpatialMode::Bilateral3x3 => Some(&self.bilateral_3x3),
            FusedSpatialMode::ChromaOnlyHalfRes3x3 => Some(&self.chroma_half_3x3),
        }
    }

    pub fn select_mut(&mut self, mode: FusedSpatialMode) -> Option<&mut ComputePipeline> {
        match mode {
            FusedSpatialMode::Off => None,
            FusedSpatialMode::Bilateral5x5 => Some(&mut self.bilateral),
            FusedSpatialMode::ChromaOnlyHalfRes => Some(&mut self.chroma_half),
            FusedSpatialMode::Bilateral3x3 => Some(&mut self.bilateral_3x3),
            FusedSpatialMode::ChromaOnlyHalfRes3x3 => Some(&mut self.chroma_half_3x3),
        }
    }

    pub(crate) fn release_slot_after_fence(&self, slot: usize) -> Result<(), GpuError> {
        self.bilateral.release_slot_after_fence(slot)?;
        self.chroma_half.release_slot_after_fence(slot)?;
        self.bilateral_3x3.release_slot_after_fence(slot)?;
        self.chroma_half_3x3.release_slot_after_fence(slot)?;
        Ok(())
    }
}
