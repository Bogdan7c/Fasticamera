//! Записи слоя `processing_zoom`, добавленные сессией 04: `processing_params`, `zoom_plan`, `zoom_plan_changed`,
//! `stream_change`. Сводки шейдеров слоя (сессия 01a) идут по своей полосе и здесь не описаны.
//!
//! Все записи — значения фиксированного размера без кучи (`Copy`). Число, которое не конечно, `serde_json` пишет как
//! `null`; необязательное поле без значения в строку не попадает.

use serde::Serialize;

use super::stages::{LookFingerprint, ProcessingStageSet};
use super::vocab::{
    ParamChangeSet, ProcessingParamsCause, StreamChangeCause, ZoomPlanKind, ZoomPlanSource, ZoomSampling,
};
use crate::record::{CAMERA_ID_CAPACITY, InlineText, StaticLabel};

/// `processing_params`: полное состояние обработки кадра. Пишется, когда пересчитаны параметры ISP (каждый исход
/// `Resolved`), сменился набор стадий ISP при прежних параметрах (запись на первом кадре с новым набором, не пересчёт),
/// а также как ПОВТОР текущего состояния на первом кадре нового файла журнала и после включения слоя (FR36). Повод
/// назван в `cause`. Значения полей — действующие на кадре, во всех случаях полные.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProcessingParamsRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Повод записи (явный у каждой записи).
    pub cause: ProcessingParamsCause,
    /// Какие входы изменились против прежних параметров потока (и сменился ли набор стадий). У повторов
    /// (`journal_file_start`, `layer_enabled`) пуст: повтор ничего не меняет.
    pub changed: ParamChangeSet,
    /// Белая точка `[x, y]` в диаграмме xy.
    pub white_xy: [f32; 2],
    /// Усиления баланса белого по каналам `[R, G, B]`.
    pub wb_gains: [f32; 3],
    /// Уровни чёрного по четырём каналам мозаики.
    pub black: [f32; 4],
    /// Уровень белого сенсора.
    pub white_level: f32,
    /// Матрица цвета 3×3 по строкам.
    pub ccm: [f32; 9],
    /// Рабочее цветовое пространство (метка продюсера).
    pub gamut: StaticLabel,
    /// Профиль выхода (метка продюсера).
    pub output_profile: StaticLabel,
    /// Базовая кривая тона (метка продюсера).
    pub tone_base: StaticLabel,
    /// Подтяжка экспозиции нашим AE (1,0 — без подтяжки).
    pub exposure_gain: f32,
    /// Затенение объектива (метка продюсера: например, карта есть или нет).
    pub lens_shading: StaticLabel,
    /// Набор стадий ISP, ПРИМЕНЁННЫЙ к обработке этого кадра: настроенный набор с учётом пути кадра (видеоцепочка ставит
    /// продуктовый набор, видоискатель — настроенный) и решений параметров (нет калибровки — нет виньетирования, нет
    /// таблицы вида — нет `look_lut`). Расписание статистики AWB по кадрам (пропуск на части кадров) сюда не входит:
    /// иначе набор «менялся» бы каждый период статистики.
    pub stages: ProcessingStageSet,
    /// Отпечаток вида (основа тона и все ручки) в силе: то же число, что в строках лога вида. По нему вид сверяется со
    /// снимком и логом без десятков чисел.
    pub look_fingerprint: LookFingerprint,
}

/// `zoom_plan`: план зума видео, с которым собран шаг.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ZoomPlanRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    pub kind: ZoomPlanKind,
    pub source: ZoomPlanSource,
    pub sampling: ZoomSampling,
    /// Кроп `[x, y, ширина, высота]`, пиксели сенсора.
    pub crop: [f32; 4],
    /// Размер выхода плана `[ширина, высота]`, ячейки мозаики 2×2.
    pub output_cells: [u32; 2],
    /// Шаг чтения, тысячные доли (пикселей сенсора на пиксель файла × 1000).
    pub read_step_milli: u32,
    /// Коэффициент зума владельца.
    pub zoom: f32,
    /// Счётчик смен селектора, прочитанный В МОМЕНТ ЗАПИСИ (не на кадре этой записи): селектор считает смены при приёме
    /// кадра, а запись идёт позже, на глубину упреждения. Поэтому счётчик может обгонять число уже записанных смен
    /// (`zoom_plan_changed`) и не равен числу смен «до этого кадра»; сверять надо итог за окно, а не покадрово.
    pub switches: u64,
}

/// `zoom_plan_changed`: вид плана этого шага отличается от вида прошлого шага.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ZoomPlanChangedRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    pub from: ZoomPlanKind,
    pub to: ZoomPlanKind,
    /// Счётчик смен селектора в момент записи (см. `ZoomPlanRecord::switches`): при приёме кадра он уже мог вырасти
    /// дальше этой смены.
    pub switches: u64,
}

/// `stream_change`: поколение потока увеличилось.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StreamChangeRecord {
    /// Новое поколение потока.
    pub generation: u64,
    /// Идентификатор камеры, если он известен.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<InlineText<CAMERA_ID_CAPACITY>>,
    pub cause: StreamChangeCause,
    /// Первый кадр нового поколения; у `stream_inactive` кадра нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// Время сенсора первого кадра нового поколения, нс.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensor_ns: Option<i64>,
}
