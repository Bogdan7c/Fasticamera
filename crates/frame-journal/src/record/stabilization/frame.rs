//! `stab_frame`: решение стабилизатора по выходному кадру.
//!
//! Пишется на каждый ВЫХОДНОЙ кадр (`Ready`, `Passthrough`, `Degraded`). Из-за look-ahead выходной кадр отстаёт от
//! входного: ключ записи (`frame_id`, `seq`, `sensor_ns`) — это ключ ВЫХОДНОГО кадра, по нему запись стыкуется с
//! остальными записями журнала (`video_step`, `shader_summary`), а со `stab_input` — по `frame_id`.

use serde::{Deserialize, Serialize};

use super::vocab::{
    StabDegradedReason, StabGridSource, StabHorizonBehavior, StabHorizonReference, StabMode, StabOutcome,
};

/// Сколько будущего и прошлого видел фильтр траектории на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabLookAhead {
    /// Сколько кадров будущего было в очереди.
    pub future_frames: u32,
    /// Размах будущего окна, нс.
    pub future_span_ns: i64,
    /// Размах прошлого окна, нс.
    pub past_span_ns: i64,
    /// Половина ширины ядра фильтра, нс.
    pub half_width_ns: i64,
    /// Доля сужения окна при затяжной панораме (1,0 — без сужения).
    #[serde(with = "super::scalar::number")]
    pub narrowing: f64,
}

/// Удержание горизонта на этом кадре. Все углы — радианы вокруг оси камеры, по часовой стрелке для зрителя буфера.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabHorizon {
    pub behavior: StabHorizonBehavior,
    pub reference: StabHorizonReference,
    /// Измеренный крен камеры; нет опоры — поля нет.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "super::scalar::number_option"
    )]
    pub camera_roll_rad: Option<f64>,
    /// Итоговый крен, применённый к кадру после всех ограничений.
    #[serde(with = "super::scalar::number")]
    pub applied_roll_rad: f64,
    /// Часть крена, ушедшая на выравнивание горизонта.
    #[serde(with = "super::scalar::number")]
    pub leveling_roll_rad: f64,
    /// Наклон горизонта в файле (то, что осталось завалено).
    #[serde(with = "super::scalar::number")]
    pub file_tilt_rad: f64,
    /// Выравнивание упёрлось в предел.
    pub at_limit: bool,
    /// Остаточный завал, когда выравнивание упёрлось в предел.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "super::scalar::number_option"
    )]
    pub residual_roll_rad: Option<f64>,
}

/// Запись `stab_frame`.
///
/// Соглашение `correction`: применённый поворот — это поворот ВИРТУАЛЬНОЙ камеры относительно настоящей в центре
/// кадра, радианы, `[x, y, z]` в осях камеры (`+x` вправо, `+y` вниз, `+z` в сцену, правая тройка; положительный
/// угол вокруг оси — по правилу правой руки). Нулевой поворот — «кадр как снят».
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StabFrameRecord {
    pub instance: u32,
    pub frame_id: u64,
    pub seq: u64,
    /// Время сенсора ВЫХОДНОГО кадра, нс.
    pub sensor_ns: i64,
    pub mode: StabMode,
    pub outcome: StabOutcome,
    /// Причина деградации; только при `outcome: degraded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<StabDegradedReason>,
    /// Начало дыры гироскопа, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_from_ns: Option<i64>,
    /// Конец дыры гироскопа, нс.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_to_ns: Option<i64>,
    /// Применённый поворот `[x, y, z]`, рад (соглашение — в описании типа).
    #[serde(with = "super::scalar::number_array")]
    pub correction: [f64; 3],
    /// Автозум: во сколько раз кадр увеличен, чтобы выборка не вышла за край.
    #[serde(with = "super::scalar::number")]
    pub auto_zoom: f64,
    /// Итоговый масштаб кропа.
    #[serde(with = "super::scalar::number")]
    pub crop_scale: f64,
    /// Поправка упёрлась в край поля.
    pub clamped: bool,
    /// Сетка упёрлась в границу кадра (`WarpGrid::is_boundary_clamped`): РОВНО то, что считает прежний счётчик
    /// диагностики `frames_at_bounds_limit`. Не равен `clamped`: включает предел выравнивания горизонта и не
    /// включает запасную тождественную сетку.
    pub grid_boundary_flag: bool,
    /// Откуда взята сетка кадра.
    pub grid_source: StabGridSource,
    /// Наименьший запас от источника выборки до края обработанного поля, пиксели источника; меньше нуля — за краем.
    #[serde(with = "super::scalar::number")]
    pub edge_margin_px: f64,
    /// Накопленные смещения ограничителя `[swing_x, swing_y, roll]`.
    #[serde(with = "super::scalar::number_array")]
    pub limiter: [f64; 3],
    pub look_ahead: StabLookAhead,
    pub horizon: StabHorizon,
    /// Сглаженная угловая скорость вокруг кадра, рад/с.
    #[serde(with = "super::scalar::number")]
    pub angular_speed_rad_s: f64,
    /// Наибольший сдвиг узла сетки относительно «неподвижной камеры» с тем же кропом и зумом, пиксели источника.
    #[serde(with = "super::scalar::number")]
    pub grid_shift_max_px: f64,
}
