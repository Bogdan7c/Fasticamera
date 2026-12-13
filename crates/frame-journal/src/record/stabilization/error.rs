//! Ошибки сборки записей слоя `stabilization`: то, что нельзя положить в запись без потери.

use thiserror::Error;

/// Чисел больше ёмкости массива записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{requested} numbers do not fit a record array of capacity {capacity}")]
pub struct CapacityExceeded {
    /// Ёмкость массива.
    pub capacity: usize,
    /// Сколько чисел пытались положить.
    pub requested: usize,
}

/// Строка длиннее ёмкости встроенного текста.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("a text of {requested} bytes does not fit an inline text of capacity {capacity}")]
pub struct TextTooLong {
    /// Ёмкость в байтах.
    pub capacity: usize,
    /// Длина строки в байтах.
    pub requested: usize,
}

/// Запись слоя `stabilization` не собрана: она не попадёт в журнал, а потеря будет посчитана и видна в итоге.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StabRecordError {
    /// Отсчётов гироскопа больше, чем помещается в одну запись (`GYRO_SAMPLES_PER_RECORD`).
    #[error("gyro samples: {0}")]
    GyroSamples(CapacityExceeded),
    /// Память стабилизатора длиннее `STAB_MEMORY_WORDS`.
    #[error("stabilizer memory words: {0}")]
    MemoryWords(CapacityExceeded),
    /// Идентификатор камеры длиннее встроенного текста.
    #[error("camera id: {0}")]
    CameraId(TextTooLong),
    /// Сетка крупнее ёмкости записи `stab_grid` (17×17 узлов): молча обрезать нельзя.
    #[error("warp grid {columns}x{rows} does not fit a stab_grid record (capacity {capacity_nodes} nodes)")]
    GridTooLarge {
        /// Колонок узлов.
        columns: u32,
        /// Строк узлов.
        rows: u32,
        /// Ёмкость записи в узлах.
        capacity_nodes: usize,
    },
    /// Число значений сетки не равно `колонки × строки × 2`, либо сетка пуста.
    #[error("warp grid {columns}x{rows} needs {expected} values, got {actual}")]
    GridShape {
        /// Колонок узлов.
        columns: u32,
        /// Строк узлов.
        rows: u32,
        /// Сколько значений нужно.
        expected: usize,
        /// Сколько дали.
        actual: usize,
    },
    /// Настройки стабилизатора не являются JSON-объектом: мусор не пишется в строку журнала.
    #[error("stabilizer spec is not a JSON object")]
    SpecNotObject,
    /// Настройки стабилизатора не превратились в JSON.
    #[error("stabilizer spec is not serializable: {0}")]
    SpecNotSerializable(String),
}
