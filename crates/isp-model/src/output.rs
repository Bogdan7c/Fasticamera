//! Профиль выхода (решение 184): последний шаг цепочки цвета, вынесенный в отдельную сменную часть.
//!
//! Цепочка 14a (решение 176): `… → основа тона → вид → [LUT] → W → цвета выхода → мягкое сжатие охвата → кодирование`.
//! Рабочее пространство `W` и формирование картинки (основа тона, вид) ОБЩИЕ для всех выходов; профиль выхода
//! описывает только то, что идёт ПОСЛЕ формирования: в каких основных цветах, какой кривой передачи и с какой
//! разрядностью отдавать результат, и какого «рендеринга» от картинки ждёт приёмник.
//!
//! Сейчас поддержаны два профиля: SDR sRGB (снимок) и SDR Display P3 (видоискатель на экране телефона). Остальные
//! варианты ([`OutputRendering::SceneLog`], [`OutputRendering::Hdr`], 10 бит) — ЗАДЕЛЫ под план `video`: тип
//! уже их знает, но [`OutputProfile::check_supported`] честно отвергает их различимой ошибкой
//! [`UnsupportedOutputProfile`], а `IspParams::resolve` и GPU-пути не дают им попасть в расчёт.
//!
//! # Где профиль влияет
//! * охват выхода — [`OutputProfile::gamut`] (матрица `W → цвета выхода`, выходное сжатие охвата);
//! * кодирование — [`OutputTransfer::encode`] (CPU, единственная точка выбора кривой) и
//!   `color_tail_encode_output` в `shaders/color_tail.glsl` (GPU, зеркало);
//! * поддержка — [`OutputProfile::check_supported`] (разрешение параметров и проверки GPU-путей).
//!
//! # Как добавить профиль выхода (например, Log или HDR из плана `video`)
//! 1. **Охват.** Log и HDR работают в основных цветах Rec. 2020. Добавьте вариант в [`crate::image::DisplayGamut`]
//!    (+ `Primaries::REC_2020` в `color::chromaticity`; рабочее пространство `W` у AgX уже Rec. 2020, поэтому
//!    матрица `W → выход` для него единичная) и конструктор профиля вместо `with_rendering` в тестах.
//! 2. **Кривая.** Новый вариант [`OutputTransfer`] (Log-кривая камеры, PQ или HLG) с ветками в
//!    [`OutputTransfer::encode`] и [`OutputTransfer::decode`] — компилятор укажет все `match`. На GPU — функция в
//!    `color_tail.glsl` и выбор кривой в `color_tail_encode_output` (по числу из uniform или константе
//!    специализации: смена профиля — смена варианта пайплайна, а не пересборка шейдера на лету). Паритет GPU с
//!    CPU — тестом по сетке значений, как у sRGB.
//! 3. **Рендеринг.** Для `SceneLog` картинка НЕ сжимается основой тона в 0…1 экрана (кривая сохраняет динамический
//!    диапазон сцены), для `Hdr` — сжимается к пику яркости экрана (нити, а не 0…1). Это решение формирования, а не
//!    кодирования: оно меняет ветку основы тона, поэтому требует отдельной записи решения владельца.
//! 4. **Разрядность.** 10 бит — это формат цели (кодер видео, буфер кадра), а не формула: профиль лишь несёт её,
//!    а кодер обязан принимать указанную разрядность и тегировать поток (основные цвета, кривая, диапазон).
//! 5. **Разрешение поддержки.** Уберите соответствующую ветку из [`OutputProfile::check_supported`] только когда
//!    CPU-эталон, GPU и кодер вместе умеют профиль; до этого он отвергается.
//! 6. **Тесты.** Поддержанный профиль больше не отвергается; сетка значений кривой совпадает между CPU и GPU; кадр
//!    в sRGB-профиле не меняется бит в бит.

use crate::image::DisplayGamut;
use crate::transfer::{srgb_decode, srgb_encode};
use crate::transfer_hdr::{
    DEFAULT_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS, MIN_HDR_PEAK_NITS, acescct_decode, acescct_encode, hdr_hlg_decode,
    hdr_hlg_encode, hdr_pq_decode, hdr_pq_encode,
};

/// Какого «рендеринга» от картинки ждёт приёмник.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputRendering {
    /// Картинка для SDR-экрана: основа тона сжимает сцену в 0…1 (снимок, видоискатель). Поддержан.
    DisplayReferredSdr,
    /// Log-запись: динамический диапазон сцены сохраняется кривой камеры, без «вида» экрана. ЗАДЕЛ (план `video`).
    SceneLog,
    /// HDR (PQ или HLG): сжатие к пику яркости экрана. ЗАДЕЛ (план `video`).
    Hdr,
}

/// Кривая передачи (кодирование света в сигнал 0…1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputTransfer {
    /// sRGB (IEC 61966-2-1); у Display P3 та же кривая (см. [`crate::transfer`]).
    Srgb,
    /// ITU-R BT.2100 HLG (ARIB STD-B67, 1000 нит системная гамма 1.2, диффузный белый `1.0` = 203 нит).
    HlgBt2100,
    /// SMPTE ST 2084 PQ (диффузный белый `1.0` = 203 нит, потолок `nominal_peak_nits`).
    PqSt2084 { nominal_peak_nits: u16 },
    /// Academy ACEScct (S-2016-001) поверх линейного AP1.
    Acescct,
}

impl OutputTransfer {
    /// Свет → сигнал 0…1 (`NaN → 0`). ЕДИНСТВЕННАЯ точка выбора кривой на CPU.
    pub fn encode(self, linear: f32) -> f32 {
        match self {
            Self::Srgb => srgb_encode(linear),
            Self::HlgBt2100 => hdr_hlg_encode(linear),
            Self::PqSt2084 { nominal_peak_nits } => hdr_pq_encode(linear, nominal_peak_nits),
            Self::Acescct => acescct_encode(linear),
        }
    }

    /// Обратная кривая (EOTF / inverse OETF): сигнал 0…1 → линейный свет.
    pub fn decode(self, encoded: f32) -> f32 {
        match self {
            Self::Srgb => srgb_decode(encoded),
            Self::HlgBt2100 => hdr_hlg_decode(encoded),
            Self::PqSt2084 { .. } => hdr_pq_decode(encoded),
            Self::Acescct => acescct_decode(encoded),
        }
    }
}

/// Разрядность сигнала на выходе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputBitDepth {
    /// 8 бит на канал (снимок JPEG/HEIF, кадр экрана). Поддержана.
    Eight,
    /// 10 бит на канал (видео HDR/Log). ЗАДЕЛ (план `video`): цель 10 бит появится вместе с кодером.
    Ten,
}

/// Профиль выхода не поддержан: какая именно часть профиля не согласована или не умеет считаться.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UnsupportedOutputProfile {
    /// Рендеринг (Log, HDR) ещё не реализован или несовместим с охватом/кривой профиля.
    #[error("профиль выхода не поддерживается: рендеринг {0:?} несовместим или не реализован")]
    Rendering(OutputRendering),
    /// Разрядность несовместима с рендерингом/кривой.
    #[error("профиль выхода не поддерживается: разрядность {0:?} несовместима с профилем")]
    BitDepth(OutputBitDepth),
    /// Некорректный номинальный пик HDR (`100..=10000` нит).
    #[error("профиль выхода не поддерживается: пик HDR {0} нит вне 100..=10000")]
    InvalidHdrPeakNits(u16),
}

/// Профиль выхода: рендеринг, основные цвета, кривая передачи и разрядность. Поля закрыты: профиль собирается
/// конструкторами ([`Self::srgb`], [`Self::display_p3`], [`Self::sdr`]) и «заделами» ([`Self::with_rendering`],
/// [`Self::with_bit_depth`]), а читается акцессорами.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputProfile {
    rendering: OutputRendering,
    primaries: DisplayGamut,
    transfer: OutputTransfer,
    bit_depth: OutputBitDepth,
}

impl OutputProfile {
    /// SDR sRGB, 8 бит: профиль снимка.
    pub const fn srgb() -> Self {
        Self::sdr(DisplayGamut::Srgb)
    }

    /// SDR Display P3, 8 бит: профиль видоискателя на экране телефона.
    pub const fn display_p3() -> Self {
        Self::sdr(DisplayGamut::DisplayP3)
    }

    /// SDR с основными цветами `gamut`, кривой sRGB (одна для обеих гамм) и 8 битами.
    pub const fn sdr(gamut: DisplayGamut) -> Self {
        Self {
            rendering: OutputRendering::DisplayReferredSdr,
            primaries: gamut,
            transfer: OutputTransfer::Srgb,
            bit_depth: OutputBitDepth::Eight,
        }
    }

    /// 10-бит HDR HLG (ITU-R BT.2100) в основных цветах Rec. 2020.
    pub const fn hdr_hlg_bt2020() -> Self {
        Self {
            rendering: OutputRendering::Hdr,
            primaries: DisplayGamut::Rec2020,
            transfer: OutputTransfer::HlgBt2100,
            bit_depth: OutputBitDepth::Ten,
        }
    }

    /// 10-бит HDR10 PQ (SMPTE ST 2084) в основных цветах Rec. 2020 с пиком `nominal_peak_nits`.
    pub const fn hdr_pq_bt2020(nominal_peak_nits: u16) -> Self {
        Self {
            rendering: OutputRendering::Hdr,
            primaries: DisplayGamut::Rec2020,
            transfer: OutputTransfer::PqSt2084 { nominal_peak_nits },
            bit_depth: OutputBitDepth::Ten,
        }
    }

    /// 10-бит LOG Academy ACEScct в основных цветах AP1 (`VD7`).
    pub const fn log_acescct_ap1() -> Self {
        Self {
            rendering: OutputRendering::SceneLog,
            primaries: DisplayGamut::AcesAp1,
            transfer: OutputTransfer::Acescct,
            bit_depth: OutputBitDepth::Ten,
        }
    }

    /// Номинальный пик яркости HDR (нит) для HDR-профилей; `None` для SDR и LOG.
    pub const fn hdr_peak_nits(&self) -> Option<u16> {
        match self.transfer {
            OutputTransfer::HlgBt2100 => Some(DEFAULT_HDR_PEAK_NITS),
            OutputTransfer::PqSt2084 { nominal_peak_nits } => Some(nominal_peak_nits),
            OutputTransfer::Srgb | OutputTransfer::Acescct => None,
        }
    }

    /// Тот же профиль с другим рендерингом (заделы Log/HDR; такой профиль [`Self::check_supported`] отвергает).
    #[must_use]
    pub const fn with_rendering(self, rendering: OutputRendering) -> Self {
        Self { rendering, ..self }
    }

    /// Тот же профиль с другой разрядностью (задел 10 бит; такой профиль [`Self::check_supported`] отвергает).
    #[must_use]
    pub const fn with_bit_depth(self, bit_depth: OutputBitDepth) -> Self {
        Self { bit_depth, ..self }
    }

    /// Какого рендеринга ждёт приёмник.
    pub const fn rendering(&self) -> OutputRendering {
        self.rendering
    }

    /// Основные цвета выхода (белая точка D65): из них выводятся матрица `W → выход` и выходное сжатие охвата.
    pub const fn gamut(&self) -> DisplayGamut {
        self.primaries
    }

    /// Кривая передачи выхода.
    pub const fn transfer(&self) -> OutputTransfer {
        self.transfer
    }

    /// Разрядность сигнала.
    pub const fn bit_depth(&self) -> OutputBitDepth {
        self.bit_depth
    }

    /// Умеет ли расчёт этот профиль (CPU-эталон и видео-GPU). Ветки явные, без `_ =>`:
    /// несогласованные комбинации (например, `srgb().with_rendering(Hdr)` или 10 бит при sRGB) отвергаются.
    pub fn check_supported(&self) -> Result<(), UnsupportedOutputProfile> {
        match self.rendering {
            OutputRendering::DisplayReferredSdr => {
                if !matches!(self.primaries, DisplayGamut::Srgb | DisplayGamut::DisplayP3) {
                    return Err(UnsupportedOutputProfile::Rendering(self.rendering));
                }
                if self.bit_depth != OutputBitDepth::Eight {
                    return Err(UnsupportedOutputProfile::BitDepth(self.bit_depth));
                }
                if self.transfer != OutputTransfer::Srgb {
                    return Err(UnsupportedOutputProfile::Rendering(self.rendering));
                }
                Ok(())
            }
            OutputRendering::Hdr => {
                if self.primaries != DisplayGamut::Rec2020 {
                    return Err(UnsupportedOutputProfile::Rendering(self.rendering));
                }
                match self.transfer {
                    OutputTransfer::HlgBt2100 => {}
                    OutputTransfer::PqSt2084 { nominal_peak_nits } => {
                        if !(MIN_HDR_PEAK_NITS..=MAX_HDR_PEAK_NITS).contains(&nominal_peak_nits) {
                            return Err(UnsupportedOutputProfile::InvalidHdrPeakNits(nominal_peak_nits));
                        }
                    }
                    OutputTransfer::Srgb | OutputTransfer::Acescct => {
                        return Err(UnsupportedOutputProfile::Rendering(self.rendering));
                    }
                }
                if self.bit_depth != OutputBitDepth::Ten {
                    return Err(UnsupportedOutputProfile::BitDepth(self.bit_depth));
                }
                Ok(())
            }
            OutputRendering::SceneLog => {
                if self.primaries != DisplayGamut::AcesAp1 || self.transfer != OutputTransfer::Acescct {
                    return Err(UnsupportedOutputProfile::Rendering(self.rendering));
                }
                if self.bit_depth != OutputBitDepth::Ten {
                    return Err(UnsupportedOutputProfile::BitDepth(self.bit_depth));
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
