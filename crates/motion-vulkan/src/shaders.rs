//! Вшитые SPIR-V шейдеры совмещения по картинке (генерирует `build.rs`: `name.comp` → `blobs::NAME_COMP`).

/// Константы со SPIR-V.
pub(crate) mod blobs {
    include!(concat!(env!("OUT_DIR"), "/shader_blobs.rs"));
}
