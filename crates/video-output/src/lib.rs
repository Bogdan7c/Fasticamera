//! `video-output` — координатор жизненного цикла видеозаписи и порты контейнера.
//!
//! Изолированный crate роли `output` (`scripts/crate-boundaries.toml`, правило
//! `video-output-isolated`): зависит только от [`video_contract`] и [`shell_contract`],
//! без Android/JNI, MediaCodec, камеры, GPU и UI. Вся логика пауз, сдвига PTS, контроля
//! свободного места и гарантированной финализации при сбоях тестируется на ПК.

pub mod coordinator;
pub mod mov_muxer;
pub mod ports;
pub mod sample_clock;
pub mod storage;
pub mod storage_preflight;
pub mod timeline;

pub use coordinator::{
    CoordinatorAction, CoordinatorError, CoordinatorPhase, PauseOutcome, RenderPauseDirective, SavedRecording,
    VideoRecordingCoordinator,
};
pub use mov_muxer::{
    MovAudioCodec, MovAudioTrackConfig, MovMuxerConfig, MovMuxerError, MovVideoTrackConfig, QuickTimeMovMuxer,
    WrittenVideoSample, build_aac_lc_audio_specific_config,
};
pub use ports::{
    ActiveVideoEncoder, AudioGuardMode, ClockPort, ContainerCheckpoint, ContainerSinkError, ContainerTrackId,
    ContainerTrackKind, EncodedPacket, EncoderFinishStats, EncoderHealth, EncoderPauseState, InMemoryContainerSink,
    LifecycleGuardPort, StoragePortError, VideoContainerSink, VideoEncoderPort, VideoEncoderPortError,
    VideoSessionOpenRequest,
};
pub use sample_clock::VideoSampleClock;
pub use storage::{
    RecordingSpaceBudget, ResolvedStorageTarget, SeekableFdWriter, StartRejected, StorageIoFailureKind,
    StoragePreflightReport, StorageTargetResolver, audio_bitrate_bps_for, classify_io_error,
};
pub use storage_preflight::{
    StorageGrant, StoragePreflightSnapshot, StorageRefusal, StorageVerdict, evaluate_known_free_space,
    evaluate_storage, space_budget_for,
};
pub use timeline::{PauseTimeline, TimelineError, TimestampMapping};
