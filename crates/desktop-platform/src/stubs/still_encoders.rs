//! Кодеры снимка на ПК: оба настоящие — HEIF программой `heif-enc` ([`crate::still::heif`]), JPEG — кодом на Rust
//! ([`crate::still::jpeg`]). Здесь только их общий адрес среди служб оболочки.

pub use crate::still::heif::{DesktopHeifEncoder, HEIF_NOTICE_KEY};
pub use crate::still::jpeg::DesktopJpegCompressor;
