//! Сборка шейдеров совмещения по картинке: `shaders/*.comp` → SPIR-V в `OUT_DIR` + модуль констант.
//!
//! Использует общий сборщик `gpu-vulkan` (glslc и spirv-val из закреплённого NDK, решение 33).

#[path = "../gpu-vulkan/build_support/shader_tools.rs"]
mod shader_tools;

fn main() {
    if let Err(message) = shader_tools::build_shader_blobs_from_cargo_env() {
        eprintln!("\nошибка сборки шейдеров motion-vulkan: {message}\n");
        std::process::exit(1);
    }
}
