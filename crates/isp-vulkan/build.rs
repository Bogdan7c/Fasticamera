//! Сборка шейдеров `isp-vulkan`: `shaders/*.{vert,frag,comp}` → SPIR-V в `OUT_DIR` + модуль констант.
//!
//! Логика общая с `gpu-vulkan` (glslc и spirv-val из закреплённого NDK, решение 33): файл
//! `gpu-vulkan/build_support/shader_tools.rs` самодостаточен и подключается сюда по пути.
//! Общие заголовки `gpu-vulkan` (`shader_summary.glsl` — «сводка шейдера», flight-recorder 01a) доступны через
//! `#include`: каталог `../gpu-vulkan/shaders` — дополнительный каталог поиска, свой каталог шейдеров главнее.

#[path = "../gpu-vulkan/build_support/shader_tools.rs"]
mod shader_tools;

/// Каталог общих заголовков шейдеров `gpu-vulkan` относительно `Cargo.toml` этого crate.
const GPU_VULKAN_SHADERS: &str = "../gpu-vulkan/shaders";

fn main() {
    if let Err(message) =
        shader_tools::build_shader_blobs_with_include_directories_from_cargo_env(&[GPU_VULKAN_SHADERS])
    {
        eprintln!("\nошибка сборки шейдеров isp-vulkan: {message}\n");
        std::process::exit(1);
    }
}
