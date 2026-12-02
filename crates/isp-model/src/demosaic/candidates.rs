//! Кандидаты демозаика полного разрешения для развилки формы ISP (сессия `denoise 07` / `16b`).
//!
//! Отделены от продуктового [`super::DemosaicMethod`], чтобы не менять контракты и типы
//! действующих видоискателя и снимка.

#[path = "bilinear.rs"]
mod bilinear;
#[path = "half_res_guided.rs"]
mod half_res_guided;
#[path = "hamilton_adams.rs"]
mod hamilton_adams;

use crate::image::{LinearCameraRgb, WhiteBalancedMosaic};

/// Кандидат демозаика для стенда и развилки `denoise 07`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DemosaicCandidate {
    /// Эталон фото: Menon 2007 с шагом уточнения (8 проходов на GPU).
    Menon,
    /// Однопроходная направленная интерполяция Hamilton–Adams 5×5 с гладким весом градиента.
    HamiltonAdams,
    /// Направленная яркость `G_full` (5×5) + половинные цветоразности ячеек 2×2.
    HalfResGuided,
    /// Простейшая билинейная интерполяция 3×3 (нижняя граница цены и качества).
    Bilinear,
}

impl DemosaicCandidate {
    /// Все кандидаты в порядке убывания сложности.
    pub const ALL: [Self; 4] = [Self::Menon, Self::HamiltonAdams, Self::HalfResGuided, Self::Bilinear];

    /// Короткое название для таблиц и отчётов.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Menon => "Menon 2007",
            Self::HamiltonAdams => "Hamilton-Adams 5x5",
            Self::HalfResGuided => "HalfResGuided",
            Self::Bilinear => "Bilinear 3x3",
        }
    }
}

/// Выполняет выбранный кандидат демозаика на CPU в f32 (эталон для GPU-паритета и метрик).
pub fn demosaic_candidate(mosaic: &WhiteBalancedMosaic, candidate: DemosaicCandidate) -> LinearCameraRgb {
    match candidate {
        DemosaicCandidate::Menon => super::demosaic_quality(mosaic),
        DemosaicCandidate::HamiltonAdams => hamilton_adams::demosaic_hamilton_adams(mosaic),
        DemosaicCandidate::HalfResGuided => half_res_guided::demosaic_half_res_guided(mosaic),
        DemosaicCandidate::Bilinear => bilinear::demosaic_bilinear(mosaic),
    }
}

#[cfg(test)]
#[path = "candidates_tests.rs"]
mod tests;
