//! Рабочая частота видеокодера (`MediaFormat.KEY_OPERATING_RATE`) как намерение, а не голое число.
//!
//! Кодеру при настройке сообщают две частоты: `KEY_FRAME_RATE` — частота файла (сколько кадров в секунду задумано
//! в записи) и `KEY_OPERATING_RATE` — на какой частоте кодеру придётся реально работать; по ней драйвер планирует
//! ресурсы и выбирает рабочие точки (документация Android: нужна, например, когда файл 30 к/с, а кадры идут втрое
//! чаще). Всегда выставлялось «рабочая = частоте файла». Запуск с параметром `encoder_operating_rate_percent`
//! (`device-smoke.sh --encoder-operating-rate-percent N`) даёт владельцу сравнить A/B, не пересобирая приложение,
//! поднимает ли запас по рабочей частоте скорость кодера на `4K60`.
//!
//! Этот модуль — единственный владелец правила: допустимый диапазон, умолчание и расчёт числа для кодера. Провод
//! (`video_recorder_wire`, `video_probe_wire`) просит у него готовое целое число, а сам не считает.
//!
//! Нейтральный модуль (собирается и тестируется на ПК).

use std::fmt;

/// Наименьший допустимый процент: рабочая частота не ниже частоты файла (ниже — кодер не успевал бы в реальном
/// времени, это не режим сравнения, а поломка).
pub const MIN_OPERATING_RATE_PERCENT: u32 = 100;

/// Наибольший допустимый процент: запас в четыре раза — потолок, выше которого драйверы начинают отвергать
/// настройку, а сравнение теряет смысл.
pub const MAX_OPERATING_RATE_PERCENT: u32 = 400;

/// Сколько процентов составляет «рабочая частота равна частоте файла».
const PERCENT_OF_FRAME_RATE_MATCH: u32 = 100;

/// Процент сверх сотни: `101..=400`. Сотня — это [`EncoderOperatingRate::MatchesFrameRate`], а не процент,
/// поэтому значение `100` здесь невозможно и одна и та же настройка не записывается двумя способами.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaisedPercent(u32);

impl RaisedPercent {
    /// Сколько процентов от частоты файла (`101..=400`).
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Какую рабочую частоту просить у кодера относительно частоты файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncoderOperatingRate {
    /// Рабочая частота равна частоте файла (поведение приложения всегда, пока параметр запуска не задан).
    #[default]
    MatchesFrameRate,
    /// Рабочая частота выше частоты файла на заданный процент: `fps × процент / 100`.
    PercentOfFrameRate(RaisedPercent),
}

/// Присланный процент вне допустимых пределов: запуск отвергается громко, а не подменяется молча.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "encoder_operating_rate_percent = {value}: нужно целое от {} до {}",
    MIN_OPERATING_RATE_PERCENT,
    MAX_OPERATING_RATE_PERCENT
)]
pub struct EncoderOperatingRateError {
    /// Присланное значение, %.
    pub value: u32,
}

impl EncoderOperatingRate {
    /// Собирает намерение из процента запуска. `100` — «как частота файла», `101..=400` — запас, остальное — ошибка.
    pub const fn from_percent(percent: u32) -> Result<Self, EncoderOperatingRateError> {
        if percent == PERCENT_OF_FRAME_RATE_MATCH {
            Ok(Self::MatchesFrameRate)
        } else if percent > PERCENT_OF_FRAME_RATE_MATCH && percent <= MAX_OPERATING_RATE_PERCENT {
            Ok(Self::PercentOfFrameRate(RaisedPercent(percent)))
        } else {
            Err(EncoderOperatingRateError { value: percent })
        }
    }

    /// Процент от частоты файла (для отчётов и журнала): `100` для [`Self::MatchesFrameRate`].
    pub const fn percent(self) -> u32 {
        match self {
            Self::MatchesFrameRate => PERCENT_OF_FRAME_RATE_MATCH,
            Self::PercentOfFrameRate(percent) => percent.get(),
        }
    }

    /// Рабочая частота для кодера при частоте файла `frame_rate` к/с: `frame_rate × процент / 100`, округление
    /// до ближайшего целого, половина — вверх. Результат не бывает меньше `frame_rate` (процент не ниже сотни) и
    /// не выходит за `i32` (счёт ведётся в `i64`, потолок — `i32::MAX`).
    pub fn operating_rate_for(self, frame_rate: i32) -> i32 {
        let scaled = i64::from(frame_rate) * i64::from(self.percent());
        // Половина знаменателя — поправка округления «половина вверх».
        let rounded = (scaled + i64::from(PERCENT_OF_FRAME_RATE_MATCH) / 2) / i64::from(PERCENT_OF_FRAME_RATE_MATCH);
        i32::try_from(rounded).unwrap_or(i32::MAX)
    }
}

impl fmt::Display for EncoderOperatingRate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MatchesFrameRate => formatter.write_str("рабочая = частоте файла (100%)"),
            Self::PercentOfFrameRate(percent) => {
                write!(formatter, "рабочая = {}% от частоты файла", percent.get())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hundred_percent_is_the_default_and_matches_the_file_rate_exactly() {
        let rate = EncoderOperatingRate::from_percent(100).expect("сотня допустима");
        assert_eq!(rate, EncoderOperatingRate::MatchesFrameRate);
        assert_eq!(rate, EncoderOperatingRate::default());
        for frame_rate in [24, 30, 50, 60, 120] {
            assert_eq!(rate.operating_rate_for(frame_rate), frame_rate);
        }
    }

    #[test]
    fn the_range_edges_are_accepted_and_the_values_just_outside_are_refused() {
        assert_eq!(
            EncoderOperatingRate::from_percent(101).map(EncoderOperatingRate::percent),
            Ok(101)
        );
        assert_eq!(
            EncoderOperatingRate::from_percent(400).map(EncoderOperatingRate::percent),
            Ok(400)
        );
        for outside in [0, 1, 99, 401, 1000, u32::MAX] {
            assert_eq!(
                EncoderOperatingRate::from_percent(outside),
                Err(EncoderOperatingRateError { value: outside }),
                "{outside}% вне диапазона"
            );
        }
    }

    #[test]
    fn the_operating_rate_is_fps_times_percent_over_a_hundred() {
        let at = |percent: u32, frame_rate: i32| {
            EncoderOperatingRate::from_percent(percent)
                .expect("допустимый процент")
                .operating_rate_for(frame_rate)
        };
        assert_eq!(at(150, 60), 90);
        assert_eq!(at(200, 60), 120);
        assert_eq!(at(400, 60), 240);
        assert_eq!(at(125, 24), 30);
        assert_eq!(at(110, 30), 33);
    }

    #[test]
    fn rounding_goes_to_the_nearest_whole_fps_with_halves_up() {
        let at = |percent: u32, frame_rate: i32| {
            EncoderOperatingRate::from_percent(percent)
                .expect("допустимый процент")
                .operating_rate_for(frame_rate)
        };
        // 60 × 1,01 = 60,6 → 61; 30 × 1,01 = 30,3 → 30; 50 × 1,01 = 50,5 → 51 (половина вверх).
        assert_eq!(at(101, 60), 61);
        assert_eq!(at(101, 30), 30);
        assert_eq!(at(101, 50), 51);
    }

    #[test]
    fn the_result_never_drops_below_the_file_rate_and_never_overflows() {
        for percent in MIN_OPERATING_RATE_PERCENT..=MAX_OPERATING_RATE_PERCENT {
            let rate = EncoderOperatingRate::from_percent(percent).expect("в диапазоне");
            for frame_rate in [1, 24, 30, 50, 60, 120] {
                assert!(
                    rate.operating_rate_for(frame_rate) >= frame_rate,
                    "{percent}% от {frame_rate}"
                );
            }
        }
        let rate = EncoderOperatingRate::from_percent(400).expect("потолок допустим");
        assert_eq!(
            rate.operating_rate_for(i32::MAX),
            i32::MAX,
            "потолок i32 без переполнения"
        );
    }

    #[test]
    fn the_error_names_the_field_the_value_and_the_range() {
        let message = EncoderOperatingRate::from_percent(450)
            .expect_err("450 вне диапазона")
            .to_string();
        assert!(message.contains("encoder_operating_rate_percent"), "{message}");
        assert!(message.contains("450"), "{message}");
        assert!(message.contains("100") && message.contains("400"), "{message}");
    }
}
