//! Сборка шейдеров временного слоя: `shaders/*.comp` → SPIR-V в `OUT_DIR` + модуль констант.
//!
//! Логика общая с `gpu-vulkan` (glslc и spirv-val из закреплённого NDK, решение 33). Общие заголовки `isp-vulkan`
//! (`mosaic_plane_meaning.glsl` — смысл плоскости мозаики для стадий, `front_levels_summary.glsl` — сводка уровней) и общие
//! заголовки `gpu-vulkan` (`shader_summary.glsl` — «сводка шейдера», flight-recorder 01a) доступны через `#include`.

#[path = "../gpu-vulkan/build_support/shader_tools.rs"]
mod shader_tools;

/// Каталог общих заголовков шейдеров `isp-vulkan` относительно `Cargo.toml` этого crate.
const ISP_VULKAN_SHADERS: &str = "../isp-vulkan/shaders";
/// Каталог общих заголовков шейдеров `gpu-vulkan` относительно `Cargo.toml` этого crate (после каталога `isp-vulkan`).
const GPU_VULKAN_SHADERS: &str = "../gpu-vulkan/shaders";

fn main() {
    if let Err(message) = shader_tools::build_shader_blobs_with_include_directories_from_cargo_env(&[
        ISP_VULKAN_SHADERS,
        GPU_VULKAN_SHADERS,
    ]) {
        eprintln!("\nошибка сборки шейдеров denoise-vulkan: {message}\n");
        std::process::exit(1);
    }
}
