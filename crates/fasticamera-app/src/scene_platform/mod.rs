//! Платформа службы RAW-сцены (sim-04, P7b): то, что превращает порты службы ([`crate::scene_recording`]) в настоящее
//! железо телефона. Служба и рекордер платформу не знают; здесь она подключается.
//!
//! * [`SceneStreamControl`] — потоки кадров: тумблер «RAW Scene» → флаг чтения процессором, очередь рекордера,
//!   перезапуск потока; вход потока рекордеру (E100, E63);
//! * [`SharedGyroSource`] — гироскоп один на всех (стабилизатор и сцена читают одно кольцо);
//! * [`SceneSensors`] — датчики сцены; [`SceneAudio`] — сырой звук микрофона;
//! * [`PresetBankDenoiseMemory`] — память шумодава для вычисления длины разгона сцены;
//! * [`SceneConfigTexts`] — снимки конфигурации; [`settings_snapshot_source`] — действующие настройки у владельца
//!   (не копия файла), [`versions_source`] — версии форматов и ревизия сборки;
//!   [`StatvfsFreeSpace`], [`SystemSceneClock`] — порты рекордера;
//! * [`PlatformFrameBytes`] — чтение буфера кадра процессором.
//!
//! Все части, кроме чтения буфера кадра, нейтральны: тестируются на ПК с подставными датчиками, микрофоном и потоком.

mod assembly;
mod audio;
mod config_source;
mod config_sources;
mod denoise_memory;
mod frame_bytes;
mod recorder_ports;
mod restart;
mod sensors;
mod settings_snapshot;
mod shared_gyro;
mod stream_control;
mod stream_port;
mod versions;

pub use assembly::{ScenePlatformParts, assemble_wiring, attach_camera_restart, create_stream_control};
pub use audio::{SceneAudio, SceneAudioSettings};
pub use config_source::{ConfigTextSource, SceneConfigTexts, look_snapshot_text};
pub use config_sources::{SceneConfigInputs, applied_profile_texts, scene_config_sources};
pub use denoise_memory::PresetBankDenoiseMemory;
pub use frame_bytes::PlatformFrameBytes;
pub use recorder_ports::{StatvfsFreeSpace, SystemSceneClock};
pub use restart::{HandleStreamRestarter, RestartRequest, StreamRestarter};
pub use sensors::SceneSensors;
pub use settings_snapshot::{effective_settings_snapshot_text, settings_snapshot_source};
pub use shared_gyro::{SceneGyroSource, SharedGyroSource};
pub use stream_control::{SceneStreamControl, SceneStreamSettings};
pub use stream_port::{EnsureOutcome, RawSceneStreamPort, ReconcileOutcome};
pub use versions::{
    AlgorithmVersions, VERSIONS_DOCUMENT_FORMAT, profile_schema_of, versions_document, versions_source,
};
