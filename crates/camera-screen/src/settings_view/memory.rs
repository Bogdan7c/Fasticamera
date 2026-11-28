//! Память съёмки (решение 348): перевод живых значений экрана в слова словаря настроек и обратно.

use settings_contract::{ExposureBiasEv, RememberedAspect, RememberedRaw};

use crate::settings::{AspectRatio, RawCapture};

pub(crate) fn remembered_aspect(aspect: AspectRatio) -> RememberedAspect {
    match aspect {
        AspectRatio::FourByThree => RememberedAspect::FourByThree,
        AspectRatio::SixteenByNine => RememberedAspect::SixteenByNine,
        AspectRatio::Square => RememberedAspect::Square,
    }
}

pub(crate) fn aspect_of_remembered(aspect: RememberedAspect) -> AspectRatio {
    match aspect {
        RememberedAspect::FourByThree => AspectRatio::FourByThree,
        RememberedAspect::SixteenByNine => AspectRatio::SixteenByNine,
        RememberedAspect::Square => AspectRatio::Square,
    }
}

pub(crate) fn remembered_raw(raw: RawCapture) -> RememberedRaw {
    match raw {
        RawCapture::Off => RememberedRaw::Off,
        RawCapture::On => RememberedRaw::On,
    }
}

pub(crate) fn raw_of_remembered(raw: RememberedRaw) -> RawCapture {
    match raw {
        RememberedRaw::Off => RawCapture::Off,
        RememberedRaw::On => RawCapture::On,
    }
}

/// Поправка для памяти: значение вне допустимого диапазона словаря (бывает только при шаге/пределах, которых
/// словарь не знает) не запоминается нулём молча, а отдаётся как `None` — вызывающий не шлёт память.
pub(crate) fn remembered_bias(ev: f32) -> Option<ExposureBiasEv> {
    ExposureBiasEv::try_from(ev).ok()
}
