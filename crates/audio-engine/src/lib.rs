//! `audio-engine` — чистый Rust DSP-тракт звука и телеметрия уровней (`VA5`).
//!
//! Нейтральный crate (`scripts/crate-boundaries.toml`, правило `audio-engine-neutral`):
//! зависит только от [`video_contract`] и [`shell_contract`], без JNI, NDK и UI.
//! Выполняет обработку звука «Своей системы» (`AAudio UNPROCESSED`): ФВЧ от ветра,
//! плавное ручное усиление, мягкий защитный лимитер `-1 dBFS`, маршрутизацию каналов,
//! учёт калиброванного сдвига времени и публикацию уровней `VA5` без аллокаций.

pub mod biquad_hpf;
pub mod gain_limiter;
pub mod level_meter;
pub mod processor;
pub mod sample_format;
pub mod timestamp;

pub use gain_limiter::{LIMITER_CEILING_LINEAR, gain_db_to_linear};
pub use level_meter::{AtomicAudioLevelMeter, linear_to_dbfs, measure_chunk_levels};
pub use processor::{AudioDspConfig, AudioDspProcessor, AudioProcessorError, ProcessedAudioChunk};
pub use sample_format::PcmSampleFormat;
pub use timestamp::AudioClockPolicy;
