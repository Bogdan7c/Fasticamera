//! Замер шума сенсора по штативным сериям RAW (план denoise, сессия 03).
//!
//! # Что делает crate
//! Читает серии формата v1 ([`raw_series::SeriesReader`]), по каждой области и позиции квадрата 2×2
//! считает временную статистику пикселей (среднее и несмещённая дисперсия по кадрам), собирает по
//! камерам и ISO зависимость «дисперсия против сигнала» (photon transfer), подгоняет `σ² = S·x + O`,
//! сверяет с профилем телефона по допуску (ворота DN13) и описывает, какой это шум: неподвижный узор,
//! полосы, связь соседей, чёрный, горячие пиксели.
//!
//! # Границы
//! * Только ПК: ни Android, ни GPU, ни продукт (правило `noise-calibration-pc-analysis-only`).
//! * Расчёт ([`analysis`], [`aggregate`], [`gate`] и меры) отделён от ввода-вывода ([`cli`], [`loader`])
//!   и форматирования ([`markdown`]): отчёт [`report::Report`] — единственный обмен между ними.
//! * Модель шума и её исходы берутся из `noise-model`; усиление виньетирования — из `isp-model`.

pub mod aggregate;
pub mod analysis;
pub mod bands;
pub mod binning;
pub mod cli;
pub mod corner;
pub mod dark;
pub mod defect_map;
pub mod error;
pub mod fit;
pub mod fixed_pattern;
pub mod flicker;
pub mod gate;
pub mod geometry;
pub mod hot_cool;
pub mod index;
pub mod levels;
pub mod loader;
pub mod markdown;
pub mod noisy_pixels;
pub mod pipeline;
pub mod raw10;
pub mod report;
pub mod robust;
pub mod series_facts;
pub mod settings;
pub mod table_export;
pub mod temporal;

pub use error::{CalibrationError, UnpackError};
pub use index::{SceneKind, SeriesEntry, SeriesSelection};
pub use report::Report;
pub use settings::AnalysisSettings;
