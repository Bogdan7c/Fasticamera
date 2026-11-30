//! Ошибки замера движения: ничего не глотаем, у каждой есть серия или файл. Код выхода различает
//! причины, чтобы скрипт мог отличить опечатку в профиле от битой серии.

use std::path::PathBuf;

use camera_motion::MotionConfigError;
use camera_motion::profile::{MotionProfileError, MotionProfileLookupError};
use noise_calibration::CalibrationError;
use raw_series::SeriesReadError;

/// Ошибка замера.
#[derive(Debug, thiserror::Error)]
pub enum MeasureError {
    /// Профиль движения не прочитан с диска.
    #[error("профиль движения {path}: {source}")]
    ProfileIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Профиль движения не годится (схема, разбор, дубли).
    #[error("профиль движения {path}: {source}")]
    ProfileInvalid {
        path: PathBuf,
        #[source]
        source: MotionProfileError,
    },
    /// Камеры серии нет в профиле или область потока пуста.
    #[error("серия {series_id}: {source}")]
    CameraGeometry {
        series_id: String,
        #[source]
        source: MotionProfileLookupError,
    },
    /// Индекс, отбор серий, распаковка RAW10 и запись файлов — ошибки общего замера.
    #[error(transparent)]
    Calibration(#[from] CalibrationError),
    /// Настройки модуля движения непригодны (модуль отказался бы и в продукте).
    #[error("серия {series_id}: настройки модуля движения: {source}")]
    MotionSettings {
        series_id: String,
        #[source]
        source: MotionConfigError,
    },
    /// Серия не читается форматом v1.
    #[error("серия {series_id}: {source}")]
    Series {
        series_id: String,
        #[source]
        source: SeriesReadError,
    },
    /// Серия читается, но замеру не годится (причина словами).
    #[error("серия {series_id}: {reason}")]
    Unusable { series_id: String, reason: String },
    /// Рабочий поток упал.
    #[error("рабочий поток замера упал: {message}")]
    WorkerPanicked { message: String },
    /// Отчёт не записан.
    #[error("запись {path}: {source}")]
    OutputIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Отчёт не сериализован.
    #[error("сериализация отчёта: {0}")]
    Json(#[from] serde_json::Error),
}

/// Что ошибка ломает: весь прогон или только свою серию.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorScope {
    /// Прогон дальше бессмыслен: профиль или настройки не годятся ни для какой серии, поток упал.
    WholeRun,
    /// Не посчитана только эта серия (битый кадр, непригодная область): остальные серии в отчёте,
    /// а эта названа в нём с причиной.
    OneSeries,
}

impl MeasureError {
    /// Чем грозит ошибка прогону (см. [`ErrorScope`]).
    pub fn scope(&self) -> ErrorScope {
        match self {
            // Камеры нет в профиле — опечатка профиля или индекса (код выхода 4): её не прячем в отчёт.
            Self::ProfileIo { .. }
            | Self::ProfileInvalid { .. }
            | Self::CameraGeometry { .. }
            | Self::MotionSettings { .. }
            | Self::WorkerPanicked { .. }
            | Self::OutputIo { .. }
            | Self::Json(_) => ErrorScope::WholeRun,
            Self::Calibration(_) | Self::Series { .. } | Self::Unusable { .. } => ErrorScope::OneSeries,
        }
    }

    /// Код выхода процесса: 3 — профиль, 4 — камеры нет в профиле, 1 — всё остальное
    /// (2 занят ошибками командной строки).
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::ProfileIo { .. } | Self::ProfileInvalid { .. } => 3,
            Self::CameraGeometry { .. } => 4,
            _ => 1,
        }
    }
}
