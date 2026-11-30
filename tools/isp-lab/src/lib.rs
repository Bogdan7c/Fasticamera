//! Стенд алгоритмов Fasticamera (план `denoise`, сессия 02): окно на ПК, где записанные серии RAW играют через
//! настоящий ISP продукта, а стадии стенда (`lab-stages`) крутятся ручками.
//!
//! # Слои
//! * [`engine`] — поток движка: серия → ISP продукта и стадии → картинка для окна. Математики ISP в стенде нет:
//!   её дают `isp-vulkan` и `isp-model`, стадии — `lab-stages`.
//! * [`ui`] — окно `egui`: раскладка, ручки, наборы, проигрывание. С движком говорит только через
//!   [`engine::EngineHandle`].
//! * [`view`], [`playback`], [`catalog`], [`config`] — чистая логика без GPU и окна (тесты без экрана).

pub mod catalog;
pub mod config;
pub mod engine;
pub mod frame_params;
pub mod gpu;
pub mod playback;
pub mod png_writer;
pub mod raw10;
pub mod removed_gain;
pub mod series_source;
pub mod snapshot;
#[cfg(test)]
mod test_series;
pub mod ui;
pub mod view;
