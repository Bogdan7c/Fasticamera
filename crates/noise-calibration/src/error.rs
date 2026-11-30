//! Ошибки замера шума: ничего не глотаем, у каждой ошибки есть серия и место.

use std::path::PathBuf;

use raw_series::SeriesReadError;

/// Ошибка чтения области кадра в плоскость отсчётов.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnpackError {
    /// Ширина вырезки не кратна четырём: RAW10 упаковывает по 4 пикселя в 5 байт.
    #[error("ширина {width} не кратна 4: RAW10 упакован группами по 4 пикселя")]
    WidthNotMultipleOfFour { width: u32 },
    /// Шаг строки меньше, чем нужно для строки пикселей.
    #[error("шаг строки {row_stride_bytes} байт меньше нужных {needed_row_bytes} для ширины {width}")]
    StrideTooSmall {
        width: u32,
        row_stride_bytes: u32,
        needed_row_bytes: u32,
    },
    /// Строк в байтах не столько, сколько в прямоугольнике.
    #[error("строк в байтах {rows}, а в прямоугольнике области {rect_rows}")]
    RowsMismatch { rows: u32, rect_rows: u32 },
    /// Байтов меньше, чем `шаг × строки`.
    #[error("байтов {actual}, а нужно {expected} (шаг × (строки − 1) + полезные байты последней строки)")]
    TooFewBytes { actual: usize, expected: usize },
}

/// Ошибка замера.
#[derive(Debug, thiserror::Error)]
pub enum CalibrationError {
    /// Не удалось прочитать файл индекса.
    #[error("индекс {path}: {source}")]
    IndexIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Строка индекса не разобрана.
    #[error("индекс {path}, строка {line}: {message}")]
    IndexSyntax {
        path: PathBuf,
        line: usize,
        message: String,
    },
    /// Серия из запроса отсутствует в индексе.
    #[error("серии {series_id} нет в индексе")]
    SeriesNotInIndex { series_id: String },
    /// Серия не читается форматом v1.
    #[error("серия {series_id}: {source}")]
    Series {
        series_id: String,
        #[source]
        source: SeriesReadError,
    },
    /// Область кадра не распаковалась.
    #[error("серия {series_id}, область {region}: {source}")]
    Unpack {
        series_id: String,
        region: String,
        #[source]
        source: UnpackError,
    },
    /// Области записанного кадра не совпали с манифестом серии.
    #[error("серия {series_id}: области кадра не совпали с манифестом: {problem}")]
    RegionLayoutMismatch { series_id: String, problem: RegionMismatch },
    /// Серия непригодна для замера (причина — словами).
    #[error("серия {series_id}: {reason}")]
    Unusable { series_id: String, reason: String },
    /// Кадры серии не помещаются в отведённую память.
    #[error("серия {series_id}: кадры занимают {needed_bytes} байт, лимит настроек {limit_bytes}")]
    MemoryLimit {
        series_id: String,
        needed_bytes: u64,
        limit_bytes: u64,
    },
    /// Карта дефектов тёмной серии относится к другому прямоугольнику, чем область серии.
    #[error("серия {series_id}, область {region}: карта дефектов серии {map_series} снята с другого прямоугольника")]
    DefectMapGeometry {
        series_id: String,
        region: String,
        map_series: String,
    },
    /// Таблицу устройства записать или прочитать не удалось (причина словами).
    #[error("таблица шума устройства: {message}")]
    Table { message: String },
    /// Нечего считать: после отбора серий не осталось.
    #[error("после отбора по сценам и номерам не осталось ни одной серии")]
    NothingSelected,
    /// Запись отчёта не удалась.
    #[error("запись {path}: {source}")]
    OutputIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Отчёт не сериализован в JSON.
    #[error("сериализация отчёта: {0}")]
    Json(#[from] serde_json::Error),
    /// Рабочий поток замера завершился аварийно.
    #[error("рабочий поток замера упал: {message}")]
    WorkerPanicked { message: String },
}

/// Чем кадр отличается от манифеста по областям.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegionMismatch {
    /// Областей в кадре не столько, сколько в манифесте.
    #[error("в кадре {found} областей, в манифесте {expected}")]
    Count { expected: usize, found: usize },
    /// Имя области не то.
    #[error("область №{index}: имя «{found}», в манифесте «{expected}»")]
    Name {
        index: usize,
        expected: String,
        found: String,
    },
    /// Прямоугольник области не тот.
    #[error("область «{name}»: прямоугольник кадра не совпадает с манифестом")]
    Rect { name: String },
    /// Распакованных отсчётов не столько, сколько пикселей в прямоугольнике.
    #[error("область «{name}»: {found} отсчётов, а в прямоугольнике {expected}")]
    SampleCount {
        name: String,
        expected: usize,
        found: usize,
    },
}
