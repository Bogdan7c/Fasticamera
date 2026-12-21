//! Настольная сборка целиком без окна (`sim-07`): приложение, собранное `assemble_app` из частей ПК, показывает
//! экран телефона на безэкранной поверхности, а тест смотрит на него снимком (E154) и нажимает событиями мыши —
//! тем же путём, что окно и агент.
//!
//! Только ПК: на Android crate настольной платформы пустой.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

mod golden;
mod live_source;
mod mouse_is_finger;
mod platform_journal;
mod screen_golden;
mod settings_restart;
mod source_camera;
mod support;
mod surface_lifecycle;
