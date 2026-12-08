//! Платформенно-нейтральная математика видеостабилизации уровня GoPro (`video-stabilization`).
//!
//! Crate не содержит GPU-вызовов, Android NDK и зависимостей от UI (проверяется правилом
//! `video-stabilization-neutral` в `scripts/crate-boundaries.toml`) и полностью отлаживается
//! и тестируется на ПК.
//!
//! # Архитектура конвейера
//! * [`gyro_integrator::GyroStreamIntegrator`] — потоковое интегрирование 400 Гц `MotionRing`
//!   в единых осях корпуса устройства (`CLOCK_BOOTTIME` + сдвиг часов из `CameraGeometry`).
//! * [`ois::OisHybridModel`] — разделение чистого гироскопа (`PureGyro`, при `OIS = OFF`)
//!   и гибридной компенсации с учётом оптостаба (`HybridWithOis`, с опорой на `TargetToReference`).
//! * [`horizon`] — комплементарное слияние гироскопа и `TYPE_GRAVITY` для `4K Horizon Leveling`
//!   и `1080p/720p 360° Horizon Lock`.
//! * [`trajectory::LookAheadPlanner`] — скользящее нулевофазовое окно `look-ahead` (4–6 кадров)
//!   в угловом пространстве `SO(3)` без фазового перехлёста и с настраиваемой реакцией на панораму
//!   ([`video_contract::PanResponseCurve`]).
//! * [`bounds`] + [`warp_grid::WarpGrid`] — генерация 2D-сетки с построчной компенсацией
//!   rolling shutter, дисторсией ширика, заделом `VA4` (`DynamicFramingCenter`) и жёстким
//!   инвариантом «0 чёрных пикселей» (страховочный авто-зум + упор).

pub mod bounds;
pub mod config;
pub mod gyro_integrator;
pub mod horizon;
pub mod ois;
pub mod rotation;
pub mod stabilizer;
pub mod trajectory;
pub mod warp_grid;
mod zoom_crop;

pub use bounds::{
    AutoZoomState, BoundedWarpParams, SafeUvBounds, full_360_lock_base_crop, max_inscribed_roll_angle_rad,
    max_no_upscale_crop_scale,
};
pub use config::{
    AutoZoomPolicy, GridDimensions, HorizonLevelingCropPolicy, MAX_GRID_NODES, MIN_GRID_NODES, ModeCropConfig,
    OisCompensationMode, RadialDistortion, StabilizationConfigError, StabilizerConfig, StabilizerConfigSpec,
    VideoOrientationHint,
};
pub use gyro_integrator::{GyroStreamIntegrator, camera_quat_to_device, device_quat_to_camera};
pub use horizon::{HorizonRollDecision, HorizonTracker, compute_horizon_roll_decision, roll_correction_to_camera_quat};
pub use ois::OisHybridModel;
pub use rotation::{Mat3, UnitQuat, Vec3};
pub use stabilizer::{
    FrameStabilizationInput, StabilizationDegradedReason, StabilizedFrame, StabilizerOutput, VideoStabilizer,
};
pub use trajectory::{LookAheadPlanner, PlannedFramePose};
pub use warp_grid::{FrameRollingShutterLut, WarpBuildParams, WarpGrid, build_warp_grid};
