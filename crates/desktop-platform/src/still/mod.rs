//! Снимок на ПК: то, что на телефоне делает платформа (`Bitmap.compress`, `HeifWriter`), а на ПК надо сделать
//! самим: JPEG — кодом на Rust, HEIC — программой `heif-enc`.

pub mod heif;
pub mod heif_config;
pub mod jpeg;
mod png_input;
mod process;
mod srgb_icc;
