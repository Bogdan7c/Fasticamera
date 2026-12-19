//! Служба RAW-сцены на настоящем рекордере (sim-04, пакет P7a): нажатие записи → сцена на накопителе.
//!
//! Настоящие: рекордер сцены, хаб кадров камеры с очередью «ни одного молча», формат сцены, чтение сцены, журнал
//! «чёрный ящик» (включённый тумблером «RAW Scene»). Подставные: камера (кадры с известными байтами), связь с
//! рендером (скриптуемые ответы о границе), датчики, микрофон, копия ответа камеры, конфиг и белое.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]
#![allow(
    dead_code,
    unused_imports,
    reason = "стенд рекордера общий: каждый файл берёт свою часть"
)]

#[path = "../../raw-series-recorder/tests/common/mod.rs"]
mod common;
#[path = "scene_recording_service/fakes.rs"]
mod scene_fakes;
#[path = "scene_recording_service/harness.rs"]
mod scene_parts;

#[path = "scene_recording_service/camera_switch.rs"]
mod camera_switch;
#[path = "scene_recording_service/lifecycle.rs"]
mod lifecycle;
#[path = "scene_recording_service/recording.rs"]
mod recording;
#[path = "scene_recording_service/rollback.rs"]
mod rollback;
#[path = "scene_recording_service/warm_up.rs"]
mod warm_up;
