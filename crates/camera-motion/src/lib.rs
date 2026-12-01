//! Движение камеры между двумя кадрами — единственный владелец ответа «как кадр A лёг на кадр B»
//! (решение 171 foundation, план denoise, сессия 04). Его берут временной слой шумодава, вид
//! «Совмещение» стенда, а потом стабилизатор и сведение серии снимка; своих оценок движения они
//! не заводят.
//!
//! # Как считается
//! * [`gyro`] — поворот камеры по гироскопу между серединами экспозиции строк двух кадров
//!   (с перекосом затвора) и перенос `K·Rᵀ·K⁻¹` в пикселях буфера.
//! * [`image_align`] — совмещение по уменьшенной яркости мозаики: пирамида, сдвиг каждой плитки
//!   сетки, устойчивая подгонка общего переноса; выбросы (движущиеся предметы) в ответ не идут.
//!   Здесь — эталон на CPU; порт на GPU и его цена на телефоне — сессия 05.
//! * [`estimator`] — сводит обе части по правилу камеры: без стабилизации гироскоп отвечает сам,
//!   со стабилизацией (основная, сдвиг линзы не читается) он только подсказка поиска.
//!
//! # Границы
//! * Модуль не знает о шумодаве, стенде и ISP и не хранит память кадров: каждый запрос получает
//!   всё нужное (метки, показания, яркость) и ничего не меняет у вызывающего — кольцо гироскопа
//!   читается копией.
//! * Нет показаний или кадры из разных потоков — различимый исход ([`MotionAnswer::Unavailable`]),
//!   а не «движения нет».
//! * Время — только по меткам сенсора ([`FrameTiming`]), не по времени прихода кадра; поправка
//!   часов гироскопа — свойство камеры ([`CameraGeometry::clock_offset`], из профиля устройства).
//! * Настройки проверяются ([`MotionConfig::validate`]): нелепое значение — ошибка, а не странный ответ.

pub mod answer;
pub mod config;
pub mod config_validation;
pub mod estimator;
pub mod geometry;
pub mod gyro;
pub mod image_align;
mod matrix3;
pub mod profile;
pub mod timing;
pub mod transform;
pub mod units;

pub use answer::{
    FrameMotion, GyroUnavailable, ImageCheck, ImageEvidence, ImageFailure, ImageVerdict, MotionAnswer,
    MotionProvenance, NoMotionReason,
};
pub use config::{GyroConfig, GyroOnlyError, ImageAlignConfig, MotionConfig, MotionLimits};
pub use config_validation::{GyroOnlyRule, ImageAlignConfigError, MotionConfigError, PositiveImageSetting};
pub use estimator::{ImagePair, MotionEstimator, PreparedGyroSeed};
pub use geometry::{CameraGeometry, CameraGeometrySpec, GeometryError, GyroAxes, GyroAxesError, OpticalStabilization};
pub use profile::{
    CameraMotionEntry, DeviceMotionProfile, MOTION_PROFILE_SCHEMA, MotionProfileError, MotionProfileLookupError,
    ProfileFacing, StreamGeometryFacts,
};
pub use timing::{
    FrameStamp, FrameTiming, FrameTimingParts, PassportTimingFields, StreamEpoch, StreamKey, TimingError,
};
pub use transform::TargetToReference;
pub use units::{BufferPoint, ClockOffset, PixelDistance};
