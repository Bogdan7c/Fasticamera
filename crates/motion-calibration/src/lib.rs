//! Замер движения камеры по записанным сериям на ПК (план denoise, сессия 04, вопрос DN14:
//! «хватает ли гироскопа, или нужно уточнение по картинке, и какое»).
//!
//! # Что делает crate
//! Для каждой пары соседних записанных кадров серии считает движение двумя независимыми путями —
//! по картинке БЕЗ подсказки (`camera_motion::image_align`, «правда») и по гироскопу
//! (`camera_motion::gyro`) — и сравнивает их в семи точках кадра. Из остатков получаются: доля
//! дрожи, которую погасила стабилизация объектива, сдвиг часов гироскопа, ось и фокус, перекос
//! затвора, доля движущегося, мерцание, дно оценки на штативе и проверка пути продукта.
//!
//! # Границы
//! * Только ПК: ни Android, ни GPU, ни продукт (правило `motion-calibration-pc-analysis-only`).
//! * Серия читается только через `raw_series::SeriesReader`; таблица серий и распаковка RAW10 —
//!   из `noise-calibration` (дублировать их запрещено).
//! * Ответ «как кадр лёг на опорный» даёт только `camera-motion`; здесь он лишь сравнивается.
//! * Расчёт отделён от ввода-вывода ([`cli`], [`series_source`]) и форматирования ([`markdown`]):
//!   [`report::MotionReport`] — единственный обмен между ними.

pub mod area_config;
pub mod axes_fit;
pub mod cli;
pub mod clock_scan;
pub mod error;
pub mod gyro_track;
pub mod linalg;
pub mod markdown;
pub mod moving;
pub mod pair;
pub mod pair_record;
pub mod pipeline;
pub mod probes;
pub mod report;
pub mod series_run;
pub mod series_source;
pub mod series_summary;
pub mod settings;
pub mod stats;
pub mod summary;
pub mod tile_rings;

pub use error::MeasureError;
pub use report::MotionReport;
pub use settings::MeasureSettings;
