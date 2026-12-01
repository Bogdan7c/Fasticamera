//! Опыты стенда насыщения над шейдерами слоя (план `denoise`, сессия 05, пакет H): какие части прохода сложения
//! стоят времени на телефоне. Только для строк абляции стенда (`TemporalDenoiser::new_with_ablation`); конфиг продукта
//! и [`crate::TemporalDenoiserConfig`] опыта не знают, и слой из конфига всегда создаётся с [`TemporalAblation::None`].
//!
//! # Как опыт попадает в шейдер
//! У опыта — СВОЙ SPIR-V (`shaders/temporal_ablation_*.comp`: макрос опыта поверх тех же файлов `.glsl`), а SPIR-V
//! продукта кода опытов не содержит вовсе. Наблюдение на Adreno 740 (механизм не выделен): сборка, где опыты были
//! ветками по specialization constant, стоила кандидату 2 30,5 мс прохода против 22,8 мс без них при битово том же
//! ответе, а ветки способа выборки по константе 2 цены не добавляют. Поэтому опыт не должен менять SPIR-V продукта.
//! Опыт меняет шейдер только тех семейств (начало памяти, кандидат 1, кандидат 2), которых касается; остальные берут
//! SPIR-V продукта. Число пайплайнов слоя то же.
//!
//! Шейдеры опытов собраны только для памяти f16 (строки абляции — f16); слой f32 с опытом шейдера не создаётся
//! ([`AblationError::NeedsF16`]).
//!
//! Часть опытов МЕНЯЕТ ответ слоя (цена карты виньетирования, встроенная распаковка f16, проверка края) — это
//! измерение цены, не кандидат: [`TemporalAblation::keeps_results`] говорит, можно ли сверять такой слой с эталоном
//! CPU. Опыты, давшие выигрыш при том же ответе, уже стали продуктом (ячейка кандидата 1 без массивов, карта один
//! раз на отсчёт, распаковка f16, кандидат 2 без плитки, группа 32×2); отвергнутые и пустые удалены — цифры в отчёте
//! пакета H сессии 05.

use denoise_model::MemoryForm;

use crate::layout::HistoryPrecision;
use crate::shaders::blobs;

/// Опыт над слоем (см. модуль).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemporalAblation {
    /// Без опыта: шейдеры и форма группы продукта.
    None,
    /// Усиление отсчёта — только баланс белого, обрезка — белый точки без карты (ответ другой: цена карты).
    ConstantGain,
    /// Встроенная распаковка f16 (`unpackHalf2x16`) вместо целочисленной (ответ другой: денормали Adreno в ноль).
    HardwareHalfDecode,
    /// Кандидат 2 без проверки края у соседей окрестности (ответ другой у края кадра: цена проверки).
    NoBoundsCheck,
    /// Рабочая группа всех пайплайнов слоя — прежняя 8×8 ячеек вместо 32×2 продукта (шейдеры продукта; ответ прежний).
    SquareCellWorkgroup,
    /// Опорная память без 3×3-проверки в shared (группа 32×2, только проверка ячейки: цена 3×3-окна).
    AnchorNoPatch3x3,
    /// Опорная память: на кадрах сложения исполняется только проход `update` без `pack` и `output`
    /// (замер стоимости будущего склеенного пути 07/08 на Adreno 740).
    AnchorUpdateOnly,
}

/// Почему слой с опытом не создан.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AblationError {
    /// Шейдеры опыта собраны только под память f16.
    #[error("опыт {ablation:?}: шейдеры опытов собраны только для памяти f16, а слой просит {precision:?}")]
    NeedsF16 {
        ablation: TemporalAblation,
        precision: HistoryPrecision,
    },
    /// Опыт относится к другой форме памяти (`FrameFollowing` против `Anchored`).
    #[error("опыт {ablation:?} не применим к форме памяти {memory_form:?}")]
    WrongMemoryForm {
        ablation: TemporalAblation,
        memory_form: MemoryForm,
    },
}

/// SPIR-V трёх семейств шейдеров слоя.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ShaderSet {
    pub restart: &'static [u8],
    pub noise_check: &'static [u8],
    pub neighbourhood_clamp: &'static [u8],
}

/// Форма рабочей группы всех пайплайнов слоя (начало памяти и оба кандидата).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CellWorkgroup {
    /// 8×8 ячеек 2×2 (прежняя форма, опыт).
    Square,
    /// 32×2 ячейки (продукт): соседние нити — соседние адреса строки, 64 нити — одна подгруппа Adreno 740.
    /// На Adreno 740 против 8×8: кандидат 1 −8 % прохода, кандидат 2 без плитки −5…−8 % (стенд `temporal_ablation`,
    /// пакет H сессии 05).
    WideRows,
}

/// Сторона прежней квадратной группы, ячеек.
const SQUARE_GROUP_SIDE: u32 = 8;
/// Ячеек по x и по y в группе продукта.
const CELL_GROUP_WIDTH: u32 = 32;
const CELL_GROUP_HEIGHT: u32 = 2;

impl CellWorkgroup {
    /// Ячеек по осям группы.
    pub(crate) const fn cells(self) -> (u32, u32) {
        match self {
            Self::Square => (SQUARE_GROUP_SIDE, SQUARE_GROUP_SIDE),
            Self::WideRows => (CELL_GROUP_WIDTH, CELL_GROUP_HEIGHT),
        }
    }
}

impl TemporalAblation {
    /// Ответ слоя с опытом равен ответу продукта (можно сверять с эталоном CPU).
    pub const fn keeps_results(self) -> bool {
        match self {
            Self::None | Self::SquareCellWorkgroup => true,
            Self::ConstantGain
            | Self::HardwareHalfDecode
            | Self::NoBoundsCheck
            | Self::AnchorNoPatch3x3
            | Self::AnchorUpdateOnly => false,
        }
    }

    /// Проверяет совместимость опыта с формой памяти.
    pub(crate) fn check_memory_form(self, memory_form: MemoryForm) -> Result<(), AblationError> {
        let valid = match self {
            Self::None => true,
            Self::ConstantGain | Self::HardwareHalfDecode | Self::NoBoundsCheck | Self::SquareCellWorkgroup => {
                memory_form == MemoryForm::FrameFollowing
            }
            Self::AnchorNoPatch3x3 | Self::AnchorUpdateOnly => memory_form == MemoryForm::Anchored,
        };
        if valid {
            Ok(())
        } else {
            Err(AblationError::WrongMemoryForm {
                ablation: self,
                memory_form,
            })
        }
    }

    /// Форма группы всех пайплайнов слоя.
    pub(crate) const fn cell_workgroup(self) -> CellWorkgroup {
        match self {
            Self::SquareCellWorkgroup => CellWorkgroup::Square,
            _ => CellWorkgroup::WideRows,
        }
    }

    /// Меняет ли опыт SPIR-V (а не только форму группы).
    const fn touches_shaders(self) -> bool {
        !matches!(self, Self::None | Self::SquareCellWorkgroup)
    }

    /// Шейдеры слоя с опытом для точности `precision`: продукт — свои шейдеры точности; опыт шейдера — только f16.
    pub(crate) fn shaders(self, precision: HistoryPrecision) -> Result<ShaderSet, AblationError> {
        self.check_memory_form(MemoryForm::FrameFollowing)?;
        if self.touches_shaders() && precision != HistoryPrecision::F16 {
            return Err(AblationError::NeedsF16 {
                ablation: self,
                precision,
            });
        }
        let product = product_shaders(precision);
        Ok(match self {
            Self::None | Self::SquareCellWorkgroup => product,
            Self::ConstantGain => ShaderSet {
                restart: blobs::TEMPORAL_ABLATION_RESTART_CONSTANT_GAIN_COMP,
                noise_check: blobs::TEMPORAL_ABLATION_NOISE_CHECK_CONSTANT_GAIN_COMP,
                ..product
            },
            Self::HardwareHalfDecode => ShaderSet {
                noise_check: blobs::TEMPORAL_ABLATION_NOISE_CHECK_HARDWARE_HALF_DECODE_COMP,
                ..product
            },
            Self::NoBoundsCheck => ShaderSet {
                neighbourhood_clamp: blobs::TEMPORAL_ABLATION_NEIGHBOURHOOD_CLAMP_NO_BOUNDS_CHECK_COMP,
                ..product
            },
            Self::AnchorNoPatch3x3 | Self::AnchorUpdateOnly => unreachable!("отсечено check_memory_form"),
        })
    }
}

/// Шейдеры продукта для точности памяти.
fn product_shaders(precision: HistoryPrecision) -> ShaderSet {
    match precision {
        HistoryPrecision::F32 => ShaderSet {
            restart: blobs::TEMPORAL_RESTART_F32_COMP,
            noise_check: blobs::TEMPORAL_NOISE_CHECK_F32_COMP,
            neighbourhood_clamp: blobs::TEMPORAL_NEIGHBOURHOOD_CLAMP_F32_COMP,
        },
        HistoryPrecision::F16 => ShaderSet {
            restart: blobs::TEMPORAL_RESTART_F16_COMP,
            noise_check: blobs::TEMPORAL_NOISE_CHECK_F16_COMP,
            neighbourhood_clamp: blobs::TEMPORAL_NEIGHBOURHOOD_CLAMP_F16_COMP,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [TemporalAblation; 5] = [
        TemporalAblation::None,
        TemporalAblation::ConstantGain,
        TemporalAblation::HardwareHalfDecode,
        TemporalAblation::NoBoundsCheck,
        TemporalAblation::SquareCellWorkgroup,
    ];

    #[test]
    fn the_product_takes_product_shaders_of_its_precision_and_square_groups() {
        for precision in HistoryPrecision::ALL {
            let set = TemporalAblation::None.shaders(precision).unwrap();
            let product = product_shaders(precision);
            assert_eq!(
                (set.restart, set.noise_check, set.neighbourhood_clamp),
                (product.restart, product.noise_check, product.neighbourhood_clamp)
            );
        }
        assert_eq!(TemporalAblation::None.cell_workgroup().cells(), (32, 2));
        assert_eq!(TemporalAblation::SquareCellWorkgroup.cell_workgroup().cells(), (8, 8));
    }

    #[test]
    fn every_shader_ablation_changes_some_family_and_refuses_f32() {
        let product = product_shaders(HistoryPrecision::F16);
        for ablation in ALL {
            let set = ablation.shaders(HistoryPrecision::F16).unwrap();
            let changed = set.restart != product.restart
                || set.noise_check != product.noise_check
                || set.neighbourhood_clamp != product.neighbourhood_clamp;
            assert_eq!(changed, ablation.touches_shaders(), "{ablation:?}");
            assert_eq!(
                ablation.shaders(HistoryPrecision::F32).is_err(),
                ablation.touches_shaders(),
                "{ablation:?}: f32 — только без опыта шейдера"
            );
        }
    }

    #[test]
    fn only_result_preserving_ablations_compare_with_the_reference() {
        let preserving: Vec<TemporalAblation> = ALL.into_iter().filter(|ablation| ablation.keeps_results()).collect();
        assert_eq!(
            preserving,
            [TemporalAblation::None, TemporalAblation::SquareCellWorkgroup]
        );
    }
}
