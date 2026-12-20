//! Android-часть оболочки: JNI, NDK и потоки платформы.
//!
//! Весь `unsafe` crate-а — в safety-модулях с `// SAFETY:`: [`native_window`],
//! `motion_event`, `sensor_thread` (датчики платформы и датчики сцены: список датчиков, описание датчика), `still_unsafe` (direct buffer и дескриптор снимка), `choreographer_thread`, `thermal_ffi`, `performance_hint_ffi`. Остальные модули безопасны
//! (`power_sampler` — поток опроса батареи через JNI, `battery_state_reader` — лёгкое чтение состояния батареи, `battery_sample_reader` — однократное чтение полного показания с током для журнала, без `unsafe`).

mod aaudio_capture;
mod audio_capture;
mod battery_sample_reader;
mod battery_state_reader;
mod callback_policy;
mod choreographer_thread;
mod haptic_query;
mod motion_event;
mod mov_recorder;
mod native_window;
mod natives;
mod performance_hint_ffi;
mod platform_calls;
mod power_sampler;
mod raw_sensors;
mod runtime;
mod saf_storage;
mod sensor_thread;
mod services;
mod still_heif_encoder;
mod still_jni;
mod still_jpeg;
mod still_media_store;
mod still_unsafe;
mod thermal_ffi;
mod thermal_monitor;
mod video_probe_recorder;
mod video_recorder;

pub use audio_capture::AndroidAudioCaptureService;
pub use natives::register_natives;
pub use performance_hint_ffi::AndroidPerformanceHints;
pub use runtime::{ShellHandles, ShellInstallError, install};
pub use services::AndroidShellServices;
pub use still_heif_encoder::AndroidHeifEncoderService;
pub use still_jpeg::AndroidJpegCompressor;
pub use still_media_store::AndroidMediaStoreService;
pub use thermal_monitor::ThermalListenerState;
pub use video_probe_recorder::AndroidVideoProbeRecorderService;
pub use video_recorder::AndroidVideoRecorderService;
