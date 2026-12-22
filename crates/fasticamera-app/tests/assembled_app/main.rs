//! Сквозные тесты общей сборки приложения (sim-06): ПК собирает то же приложение, что и телефон, одной функцией
//! `assemble_app`, из частей ПК-платформы (подставные оболочка, камера и кодер, настоящие рендер на RADV, движок
//! камеры, маршрутизатор, журнал, рекордер и муксер `.mov` продукта).
//!
//! Что доказывается (по результатам работы приложения, а не по вызовам):
//! * `full_path` — камера открыта → кадр обработан GPU ISP → кадр показан → запись дала настоящий файл `.mov`; и всё
//!   это при отсутствующих необязательных частях платформы (вторая камера, части RAW-сцены, подсказки производительности);
//! * `refused_parts` — обязательная часть отказала: сборка называет причину ошибкой, а не паникой, и дальше
//!   (рендер, камера) ничего не стартует;
//! * `two_apps` — два приложения подряд в одном процессе не делят ни конфиг, ни журнал;
//! * `port_clock` — сроки и метки приложения идут по часам, поданным платформой: на стоящих часах сроки не
//!   истекают, а запись всё равно завершается при закрытии.
//!
//! Нет GPU — `FASTICAMERA_SKIP_GPU_TESTS=1` пропускает GPU-тесты строкой `SKIP`; нет `ffmpeg`/`ffprobe` — `SKIP`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

// Общие помощники других тестовых каталогов: клип HEVC (`ffmpeg`) и «микрофон» с синусом.
#[path = "../video_recording_end_to_end/audio_fakes.rs"]
#[allow(dead_code, reason = "общие подделки звука: тесту нужна часть")]
mod audio_fakes;
#[path = "../video_mov_support/hevc.rs"]
#[allow(dead_code, reason = "общий разборщик HEVC: тесту нужна часть")]
mod hevc;

mod app;
mod calls;
mod camera;
mod config;
mod display;
mod gpu_lock;
mod headless_surface;
mod journal;
mod output;
mod platform;
mod recorder;
mod scene;
mod scratch;
mod shell;
mod still_ports;
mod video_file;
mod vsync;

mod full_path;
mod port_clock;
mod refused_parts;
mod scene_replay;
mod two_apps;
