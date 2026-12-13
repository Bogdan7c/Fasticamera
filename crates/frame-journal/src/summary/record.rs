//! Запись сводки шейдера фиксированного размера: то, что стадия отдаёт приёмнику.
//!
//! Запись — `Copy` без `String`/`Vec`: она едет по отдельной ограниченной полосе (`sync_channel` с заранее
//! выделенными местами), поэтому отдача на горячем пути — это копирование памяти, без аллокации и замка.
//! Запись целиком около 48 КБ (числа под сетку 32×32 и 12 полей; до сессии 04 было 12 КБ под 16×16), поэтому её нельзя класть в основную
//! очередь: та выросла бы в десятки раз.

use serde::Serialize;

use super::grid::JournalSummaryGrid;
use super::line::ShaderSummaryLine;
use crate::config::MAX_SUMMARY_GRID_SIDE;
use crate::record::StaticLabel;

/// Наибольшее число полей на зону. Больше — ошибка формы, а не молчаливая обрезка.
pub const MAX_SUMMARY_FIELDS: usize = 12;
/// Размер массива чисел записи: все зоны сетки 32×32 по 12 полей (12 288 слов ≈ 48 КБ).
pub const MAX_SUMMARY_WORDS: usize = (MAX_SUMMARY_GRID_SIDE * MAX_SUMMARY_GRID_SIDE) as usize * MAX_SUMMARY_FIELDS;

/// В чём стадия считает свои числа: единицы определяют, на что делить суммы (делит инструмент на ПК).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SummaryUnit {
    /// Точки выхода стадии.
    #[serde(rename = "px")]
    Pixel,
    /// Ячейки выхода стадии (стадия считает блоками, например 2×2 пикселя на нить).
    #[serde(rename = "cell")]
    Cell,
}

/// Размер в точках выхода стадии: ширина и высота (кадра или рабочей группы).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryExtent {
    pub width: u32,
    pub height: u32,
}

impl SummaryExtent {
    fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub(crate) fn as_pair(self) -> [u32; 2] {
        [self.width, self.height]
    }
}

/// К какому кадру относится сводка (ключ связи с остальными записями журнала).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryFrameKey {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Слот кольца шагов, в котором считалась сводка.
    pub slot: u32,
}

/// Описание формы сводки: чем она является и как разложена по кадру.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryShape {
    /// Стадия журнала (например `video_tail`).
    pub stage: StaticLabel,
    /// Вариант шейдера, давший сводку (например `ha_dual_lut`).
    pub variant: StaticLabel,
    /// Единицы счёта стадии.
    pub unit: SummaryUnit,
    /// Имена полей зоны; единицы закодированы в имени (`_px`, `_cells`, `_q<N>_sum`).
    pub field_names: &'static [&'static str],
    /// Эффективная сетка зон: та, что реально посчитала видеокарта (может быть мельче выбранной).
    pub grid: JournalSummaryGrid,
    /// Размер выхода стадии, точек.
    pub extent: SummaryExtent,
    /// Размер рабочей группы в точках выхода: по нему ПК-инструмент восстанавливает прямоугольники зон.
    pub group: SummaryExtent,
}

/// Форма сводки неверна: запись не собрана и в журнал не попадёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SummaryShapeError {
    /// Полей нет: сводка без чисел не нужна.
    #[error("shader summary has no fields")]
    NoFields,
    /// Полей больше предела записи.
    #[error("shader summary has {count} fields, the record holds at most {MAX_SUMMARY_FIELDS}")]
    TooManyFields { count: usize },
    /// Два поля с одним именем: в JSON получились бы повторные ключи.
    #[error("shader summary repeats the field name `{name}`")]
    DuplicateFieldName { name: &'static str },
    /// Размер выхода или рабочей группы нулевой: прямоугольники зон не восстановить.
    #[error("shader summary has an empty output or group extent")]
    EmptyExtent,
    /// Чисел не столько, сколько зон × полей.
    #[error("shader summary carries {actual} words, grid and fields need {expected}")]
    WordCountMismatch { expected: usize, actual: usize },
}

/// Сводка одного шага одной стадии. Собирается стадией через [`Self::new`] внутри замыкания отдачи.
#[derive(Clone, Copy)]
pub struct ShaderSummaryRecord {
    frame: SummaryFrameKey,
    shape: SummaryShape,
    /// Числа зон в раскладке «зона за зоной» (см. описание модуля); используется только префикс `used_words`.
    words: [u32; MAX_SUMMARY_WORDS],
    used_words: usize,
}

impl ShaderSummaryRecord {
    /// Собирает запись. `zone_words` — числа в раскладке «зона за зоной»: ровно `зон × полей` слов, где
    /// `зон` — эффективная сетка `shape.grid`.
    pub fn new(frame: SummaryFrameKey, shape: SummaryShape, zone_words: &[u32]) -> Result<Self, SummaryShapeError> {
        validate_shape(&shape)?;
        let expected = shape.grid.zone_count() * shape.field_names.len();
        // Сетка не больше 32×32, полей не больше 12: `expected` не превышает `MAX_SUMMARY_WORDS`.
        if zone_words.len() != expected {
            return Err(SummaryShapeError::WordCountMismatch {
                expected,
                actual: zone_words.len(),
            });
        }
        let mut words = [0u32; MAX_SUMMARY_WORDS];
        words[..expected].copy_from_slice(zone_words);
        Ok(Self {
            frame,
            shape,
            words,
            used_words: expected,
        })
    }

    /// Ключ кадра сводки.
    pub fn frame(&self) -> SummaryFrameKey {
        self.frame
    }

    /// Форма сводки.
    pub fn shape(&self) -> &SummaryShape {
        &self.shape
    }

    /// Числа зон (только занятая часть) в раскладке «зона за зоной».
    pub fn zone_words(&self) -> &[u32] {
        &self.words[..self.used_words]
    }

    /// Компактная форма для потока записи: хранит только занятые числа (запись очереди остаётся маленькой, а
    /// предыстория не раздувается до 48 КБ на сводку). Вызывается на потоке записи, не на горячем пути.
    pub(crate) fn pack_for_writer(&self) -> ShaderSummaryLine {
        ShaderSummaryLine::from_record(self)
    }
}

impl std::fmt::Debug for ShaderSummaryRecord {
    /// Без вывода 12 288 чисел: форма и занятая часть.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ShaderSummaryRecord")
            .field("frame", &self.frame)
            .field("shape", &self.shape)
            .field("used_words", &self.used_words)
            .finish()
    }
}

fn validate_shape(shape: &SummaryShape) -> Result<(), SummaryShapeError> {
    let names = shape.field_names;
    if names.is_empty() {
        return Err(SummaryShapeError::NoFields);
    }
    if names.len() > MAX_SUMMARY_FIELDS {
        return Err(SummaryShapeError::TooManyFields { count: names.len() });
    }
    for (index, name) in names.iter().enumerate() {
        if names[..index].contains(name) {
            return Err(SummaryShapeError::DuplicateFieldName { name });
        }
    }
    if shape.extent.is_empty() || shape.group.is_empty() {
        return Err(SummaryShapeError::EmptyExtent);
    }
    Ok(())
}
