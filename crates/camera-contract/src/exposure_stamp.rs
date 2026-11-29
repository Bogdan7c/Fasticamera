//! Метка экспозиции запроса: «с какой компенсацией EV посчитана экспозиция этого кадра» (14q, решение 344).
//!
//! Зачем. Рендер меряет сцену и предлагает цель «для среднего серого при EV 0», движок умножает её на
//! компенсацию EV. Кадры приходят на 7–8 кадров позже запроса, поэтому замеру нужна компенсация
//! **именно этого кадра**, а не последняя запрошенная: часть правил замера отсчитывает от кадра
//! («при частичном пересвете вверх нельзя»), и отсчитывать надо от кадра, приведённого к EV 0.
//!
//! Путь метки: движок ставит её в план запроса тем же вычислением, что и экспозицию, бэкенд её не
//! толкует и возвращает в результате каждого кадра этого запроса ([`FrameExposureStamp`] в
//! [`crate::three_a::ThreeAResultState`]), паспорт кадра несёт результат, замер читает.

use serde::{Deserialize, Serialize};

use crate::control::ExposureBias;

/// Как посчитана экспозиция запроса. Ставит движок, бэкенд только возвращает.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ExposureStamp {
    /// Экспозицию посчитал наш AE от цели для EV 0 с этой компенсацией: «выдержка × ISO» запроса =
    /// цель × 2^компенсация (до пределов сенсора). Кадр при EV 0 = произведение кадра / 2^компенсация.
    FromTarget { compensation: ExposureBias },
    /// Экспозиция задана явно, не от цели: ручные выдержка и ISO, вендорский AE, предвспышка, кадр
    /// серии или со вспышкой. Приводить кадр к EV 0 нечем — кадр при EV 0 и есть сам кадр.
    Explicit,
}

impl ExposureStamp {
    /// Компенсация, на которую надо поделить произведение кадра, чтобы получить кадр при EV 0.
    /// У явной экспозиции — ноль: она ни от какой цели не отсчитана.
    pub fn compensation_to_remove(self) -> ExposureBias {
        match self {
            ExposureStamp::FromTarget { compensation } => compensation,
            ExposureStamp::Explicit => ExposureBias::NONE,
        }
    }
}

/// Метка экспозиции на результате кадра.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum FrameExposureStamp {
    /// Бэкенд вернул метку запроса, который породил этот кадр.
    Echoed { stamp: ExposureStamp },
    /// Метку вернуть не удалось: контекст запроса не дошёл до колбэка, ключ незнаком или его запись
    /// уже вытеснена. Подставлять метку другого запроса нельзя — замер такой кадр пропускает.
    Lost,
}

impl FrameExposureStamp {
    /// Метка вернулась.
    pub const fn echoed(stamp: ExposureStamp) -> Self {
        FrameExposureStamp::Echoed { stamp }
    }

    /// Метка запроса, если она вернулась.
    pub fn stamp(self) -> Option<ExposureStamp> {
        match self {
            FrameExposureStamp::Echoed { stamp } => Some(stamp),
            FrameExposureStamp::Lost => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bias(ev: f32) -> ExposureBias {
        ExposureBias::from_ev(ev).expect("конечная компенсация")
    }

    #[test]
    fn a_target_stamp_removes_exactly_its_compensation() {
        let stamp = ExposureStamp::FromTarget {
            compensation: bias(-1.0),
        };
        assert_eq!(stamp.compensation_to_remove(), bias(-1.0));
    }

    #[test]
    fn an_explicit_exposure_has_nothing_to_remove() {
        assert_eq!(ExposureStamp::Explicit.compensation_to_remove(), ExposureBias::NONE);
    }

    #[test]
    fn a_lost_stamp_gives_no_stamp_and_an_echoed_one_gives_its_own() {
        let stamp = ExposureStamp::FromTarget {
            compensation: bias(2.0),
        };
        assert_eq!(FrameExposureStamp::echoed(stamp).stamp(), Some(stamp));
        assert_eq!(FrameExposureStamp::Lost.stamp(), None);
    }
}
