//! `stab_input`: что стабилизатор получил на входе кадра и что он знал о мире после этой подачи.
//!
//! Запись пишется на КАЖДЫЙ кадр, поданный в стабилизатор, включая ранние выходы (`ingest`). Вместе с
//! `gyro_samples` (сырые отсчёты) и `stab_config` (настройки) её достаточно, чтобы на ПК прогнать стабилизатор
//! заново (E28, E33). Величины, которых нет у стабилизатора, остаются необязательными и не пишутся.

use serde::{Deserialize, Serialize};

use super::bounded::{BoundedSeq, InlineText};
use super::error::StabRecordError;
use super::vocab::{
    CameraOisMode, GravityGate, GyroCoverage, OisGeometry, StabGeometrySource, StabIngest, StabLensFacing,
    TimingFallback,
};

/// Сколько слов долгой памяти стабилизатора помещается в запись (`memory.w`).
pub const STAB_MEMORY_WORDS: usize = 32;
/// Ёмкость текста идентификатора камеры (Camera2 выдаёт короткие идентификаторы вроде `"0"` или `"20"`).
pub const CAMERA_ID_CAPACITY: usize = 16;

/// Идентификатор потока камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StabStreamKey {
    /// Идентификатор камеры текстом (как в Camera2).
    pub camera: InlineText<CAMERA_ID_CAPACITY>,
    /// Поколение потока: смена камеры или пересоздание потока.
    pub epoch: u64,
}

impl StabStreamKey {
    /// Собирает ключ потока; слишком длинный идентификатор камеры — ошибка, а не обрезка.
    pub fn new(camera_id: &str, epoch: u64) -> Result<Self, StabRecordError> {
        Ok(Self {
            camera: InlineText::new(camera_id).map_err(StabRecordError::CameraId)?,
            epoch,
        })
    }
}

/// Время кадра ПОСЛЕ подстановки из памяти потока.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabTiming {
    /// Начало экспозиции, нс.
    pub exposure_start_ns: i64,
    /// Выдержка, нс.
    pub exposure_ns: i64,
    /// Перекос затвора (сколько считывается кадр сверху вниз), нс.
    pub readout_skew_ns: i64,
    /// Число строк считывания.
    pub rows: u32,
    /// Что подставлено вместо недостающего.
    pub fallback: TimingFallback,
}

/// Геометрия камеры, поданная стабилизатору.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabGeometry {
    /// Фокусное расстояние, пиксели буфера.
    #[serde(with = "super::scalar::number")]
    pub focal_px: f64,
    /// Оптическая ось `[x, y]`, пиксели буфера.
    #[serde(with = "super::scalar::number_array")]
    pub principal: [f64; 2],
    /// Матрица «оси гироскопа → оси камеры», 9 чисел по строкам.
    #[serde(with = "super::scalar::number_array")]
    pub gyro_axes: [f64; 9],
    /// Состояние OIS объектива.
    pub ois: OisGeometry,
    /// Поправка часов гироскопа к меткам кадров, нс.
    pub clock_offset_ns: i64,
    /// Откуда геометрия: из профиля или придумана. Нет поля — журнал старше sim-04d, источник неизвестен.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<StabGeometrySource>,
}

/// Показание гравитации ровно в том виде, как оно передано стабилизатору.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabGravity {
    /// Время показания, нс.
    pub t_ns: i64,
    #[serde(with = "super::scalar::number")]
    pub x: f32,
    #[serde(with = "super::scalar::number")]
    pub y: f32,
    #[serde(with = "super::scalar::number")]
    pub z: f32,
}

/// Отчёт стабилизатора о подаче кадра (`push`): как он покрыл окно кадра гироскопом.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabPushReport {
    /// Покрытие окна кадра отсчётами гироскопа.
    pub coverage: GyroCoverage,
    /// Начало дыры, нс (только при `coverage: gap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_from_ns: Option<i64>,
    /// Конец дыры, нс (только при `coverage: gap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_to_ns: Option<i64>,
    /// Начало проверенного интервала, нс.
    pub window_from_ns: i64,
    /// Конец проверенного интервала, нс.
    pub window_to_ns: i64,
    /// Сколько отсчётов в окне.
    pub samples: u32,
    /// Время первого отсчёта окна, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_ns: Option<i64>,
    /// Время последнего отсчёта окна, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ns: Option<i64>,
    /// Наибольший промежуток между соседними отсчётами окна, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_spacing_ns: Option<i64>,
    /// Измеренный поворот камеры от прошлого кадра к этому `[x, y, z]`, рад, оси камеры.
    #[serde(with = "super::scalar::number_array")]
    pub step_rotation: [f64; 3],
    /// За какое время набран этот поворот, нс.
    pub step_dt_ns: i64,
    /// Судьба показания гравитации.
    pub gravity_gate: GravityGate,
    /// Возраст показания гравитации, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gravity_age_ns: Option<i64>,
}

/// Данные из ответа камеры; камера отдаёт не всё, а запросов ради журнала нет (E30).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct StabCameraState {
    /// Режим OIS из ответа камеры.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ois_mode: Option<CameraOisMode>,
    /// Фокусное расстояние из ответа камеры, мм.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "super::scalar::number_option"
    )]
    pub focal_length_mm: Option<f32>,
}

/// Долгая память стабилизатора после этой подачи (FR31).
///
/// Раскладку слов и её версию определяет стабилизатор; журнал хранит их как есть.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabMemory {
    /// Версия раскладки слов.
    pub v: u32,
    /// Слова памяти.
    pub w: BoundedSeq<f64, STAB_MEMORY_WORDS>,
}

impl StabMemory {
    /// Собирает память; слов больше [`STAB_MEMORY_WORDS`] — ошибка, а не обрезка.
    pub fn new(layout_version: u32, words: &[f64]) -> Result<Self, StabRecordError> {
        Ok(Self {
            v: layout_version,
            w: BoundedSeq::new(words).map_err(StabRecordError::MemoryWords)?,
        })
    }
}

/// Запись `stab_input`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabInputRecord {
    /// Номер экземпляра стабилизатора за жизнь потока рендера.
    pub instance: u32,
    pub frame_id: u64,
    pub seq: u64,
    pub sensor_ns: i64,
    pub ingest: StabIngest,
    pub stream: StabStreamKey,
    pub timing: StabTiming,
    /// Геометрия камеры, поданная стабилизатору. У кадра без геометрии (`ingest: no_geometry`) поля нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<StabGeometry>,
    /// Полезная область буфера `[x, y, w, h]`.
    pub valid_area: [u32; 4],
    /// Размер выходного кадра `[w, h]`.
    pub output_extent: [u32; 2],
    /// Прямоугольник пользовательского зума `[x, y, w, h]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_zoom_crop: Option<[u32; 4]>,
    /// Прямоугольник, переданный `set_active_source_rect`, `[x, y, w, h]`. Передано `None` — поля нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_rect: Option<[u32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens_facing: Option<StabLensFacing>,
    /// Показание гравитации, переданное при подаче кадра.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gravity: Option<StabGravity>,
    /// Время последнего отсчёта гироскопа, уже отданного стабилизатору после этого вызова, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gyro_hwm_ns: Option<i64>,
    /// Отчёт стабилизатора о подаче. Есть только у кадров, дошедших до `push_frame` (`ingest: pushed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<StabPushReport>,
    pub camera: StabCameraState,
    pub memory: StabMemory,
}
