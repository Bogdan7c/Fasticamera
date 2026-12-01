//! Сборка шейдеров стадий: `shaders/*.comp` → SPIR-V в `OUT_DIR` + модуль констант.
//!
//! Логика общая с `gpu-vulkan` (glslc и spirv-val из закреплённого NDK, решение 33): файл
//! `gpu-vulkan/build_support/shader_tools.rs` самодостаточен и подключается сюда по пути.
//!
//! Общие заголовки `isp-vulkan` (`../isp-vulkan/shaders`, например `mosaic_plane_meaning.glsl` — смысл плоскости
//! мозаики для стадий) доступны шейдерам стадий через `#include`; свои заголовки стадий главнее.

#[path = "../gpu-vulkan/build_support/shader_tools.rs"]
mod shader_tools;

/// Каталог общих заголовков шейдеров `isp-vulkan` относительно `Cargo.toml` этого crate.
const ISP_VULKAN_SHADERS: &str = "../isp-vulkan/shaders";

fn main() {
    if let Err(message) =
        shader_tools::build_shader_blobs_with_include_directories_from_cargo_env(&[ISP_VULKAN_SHADERS])
    {
        eprintln!("\nошибка сборки шейдеров lab-stages: {message}\n");
        std::process::exit(1);
    }
}
