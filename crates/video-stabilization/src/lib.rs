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
//! * [`trajectory::LookAheadPlanner`] — симметричное нулевофазовое окно сглаживания в угловом
//!   пространстве `SO(3)`: без отставания на проводке и без «доползания» после остановки. Глубина
//!   `look-ahead` задаётся бюджетом задержки по времени ([`latency_budget::StabilizationLatencyBudgets`]:
//!   по умолчанию `Standard ≈ 67 мс`, `Action`/`Horizon ≈ 133 мс`, настраивается при запуске до `200 мс`),
//!   форма окна — [`trajectory_filter`], реакция на панораму — [`video_contract::PanResponseCurve`].
//! * [`orientation::LiveOrientation`] — живая ориентация ролика: поворот телефона до записи плавно
//!   переводит «верх» без пересборки стабилизатора, нажатие «Запись» замораживает его для файла.
//! * [`bounds_limiter::BoundsLimiter`] + [`bounds`] + [`warp_grid::WarpGrid`] — генерация 2D-сетки с
//!   построчной компенсацией rolling shutter, дисторсией ширика, заделом `VA4` (`DynamicFramingCenter`)
//!   и жёстким инвариантом «0 чёрных пикселей»: страховочный авто-зум, затем отступление поправки с
//!   памятью между кадрами (сдвиг раньше крена).
//! * [`PushReport`] и [`StabilizationFacts`] — факты для журнала: что стабилизатор знал о кадре при подаче
//!   (покрытие гироскопом, измеренное движение, исход гравитации) и что применил к выходному кадру (поправка,
//!   упор в край, запас до края, окно фильтра). Стабилизатор сам отдаёт эти числа и ничего не знает о журнале.
//! * [`StabilizerLongMemory`] — долгая память (смещения ограничителя, автозум, вертикаль, ориентация, поза
//!   планировщика) числами для повтора на ПК; восстановление — только под cargo-фичей `replay`.
//! * [`horizon_report::FrameHorizonReport`] — покадровый отчёт для экрана: угол встречного поворота
//!   превью («окно в мир»), признак «выравнивание на пределе», наличие опоры-вертикали.

pub mod bounds;
pub mod bounds_limiter;
pub mod config;
pub mod framing;
pub mod gyro_integrator;
pub mod horizon;
pub mod horizon_report;
pub mod latency_budget;
pub mod long_memory;
pub mod ois;
pub mod orientation;
pub mod processing_field;
pub mod rotation;
pub mod stabilizer;
mod still_reference;
pub mod trajectory;
pub mod trajectory_filter;
pub mod warp_grid;
mod zoom_crop;

pub use bounds::{
    AutoZoomState, SafeUvBounds, full_360_lock_base_crop, max_inscribed_roll_angle_rad, max_no_upscale_crop_scale,
};
pub use bounds_limiter::{BoundedWarpParams, BoundsLimiter, ContainRequest, CorrectionDemand};
pub use config::{
    AutoZoomPolicy, GridDimensions, HorizonLevelingCropPolicy, MAX_GRID_NODES, MIN_GRID_NODES, ModeCropConfig,
    OisCompensationMode, RadialDistortion, StabilizationConfigError, StabilizerConfig, StabilizerConfigSpec,
    VideoOrientationHint,
};
pub use framing::{EXACT_FRAMING_GUARD_CELLS, FramingPolicy};
pub use gyro_integrator::{GyroStreamIntegrator, camera_quat_to_device, device_quat_to_camera};
pub use horizon::{
    HorizonReference, HorizonRollDecision, HorizonTracker, compute_horizon_roll_decision,
    roll_correction_to_camera_quat,
};
pub use horizon_report::{FrameHorizonReport, LevelingStatus};
pub use latency_budget::{
    ACTION_LOOK_AHEAD_BUDGET, LatencyBudgetError, LatencyBudgetSlot, LookAheadWindow, MAX_LOOK_AHEAD_BUDGET,
    MAX_LOOK_AHEAD_FRAMES, MIN_LOOK_AHEAD_BUDGET, STANDARD_LOOK_AHEAD_BUDGET, StabilizationLatencyBudgets,
    StabilizationLatencyBudgetsSpec, look_ahead_frames,
};
pub use long_memory::{
    ALGORITHM_VERSION, LONG_MEMORY_LAYOUT_VERSION, LONG_MEMORY_WORDS, LongMemoryError, LongMemoryWords,
    StabilizerLongMemory,
};
pub use ois::{OisHybridModel, OisLensState};
pub use orientation::{LiveOrientation, OrientationUpdate, UP_TRANSITION_DURATION, UpDirection};
pub use processing_field::{ProcessingField, ProcessingFieldRequest, WINDOW_GUARD_CELLS};
pub use rotation::{Mat3, UnitQuat, Vec3};
pub use stabilizer::{
    FrameStabilizationInput, GravityGate, GridSource, GyroCoverage, PushReport, StabilizationDegradedReason,
    StabilizationFacts, StabilizedFrame, StabilizerOutput, VideoStabilizer,
};
pub use still_reference::StillReference;
pub use trajectory::{LookAheadPlanner, PlannedFramePose};
pub use warp_grid::{FrameRollingShutterLut, RollingShutterLensModel, WarpBuildParams, WarpGrid, build_warp_grid};
