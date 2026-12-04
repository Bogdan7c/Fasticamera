//! Форматирование подписей выдержки, ISO и режима для капли у затвора, карточки и капсулы `CALIBRATE`.
//!
//! Все строки используют только ASCII-символы, присутствующие в `crates/ui-draw/assets/bake.json`.

use camera_contract::control::{ExposureTime, Iso};

/// Заглушка, пока первый кадр от камеры ещё не принёс фактические выдержку/ISO.
pub const MISSING_VALUE_TEXT: &str = "--";

/// Заголовок шкалы выдержки в карточке.
pub const SHUTTER_LABEL: &str = "SHUTTER";

/// Заголовок шкалы ISO в карточке.
pub const ISO_LABEL: &str = "ISO";

/// Подпись кнопки сброса отдельной оси в автомат.
pub const AUTO_PILL_LABEL: &str = "Auto";

/// Порог в секундах, с которого выдержка показывается десятичной долей секунды (`0.3s`), а не дробью (`1/4`).
const DECIMAL_SECONDS_THRESHOLD: f64 = 0.295;

/// Порог, с которого выдержка переходит в «секунды без нуля» (`1s`), а не `0.9s`.
const WHOLE_SECOND_ROUNDING_THRESHOLD: f64 = 0.95;

/// Допуск для вывода целых секунд без `.0` (`1s`, `2s`, а не `1.0s`).
const INTEGER_SECOND_TOLERANCE: f64 = 0.05;

/// Форматирует выдержку в привычную фотографу запись:
/// * короче `~0,3 с` — дробь `1/10000`, `1/1000`, `1/60`, `1/20`, `1/4`;
/// * от `0,3 с` до `0,94 с` — `0.3s`, `0.5s`, `0.8s`;
/// * от `0,95 с` — `1s`, `1.3s`, `2s`.
pub fn format_shutter(exposure: ExposureTime) -> String {
    let secs = exposure.duration().as_secs_f64();
    if !secs.is_finite() || secs <= 0.0 {
        return MISSING_VALUE_TEXT.to_owned();
    }
    if secs >= WHOLE_SECOND_ROUNDING_THRESHOLD {
        let rounded_whole = secs.round();
        if (secs - rounded_whole).abs() < INTEGER_SECOND_TOLERANCE {
            return format!("{rounded_whole:.0}s");
        }
        return format!("{secs:.1}s");
    }
    if secs >= DECIMAL_SECONDS_THRESHOLD {
        let tenths = (secs * 10.0).round() / 10.0;
        if tenths >= WHOLE_SECOND_ROUNDING_THRESHOLD {
            return "1s".to_owned();
        }
        return format!("{tenths:.1}s");
    }
    let denominator = (1.0 / secs).round().max(1.0) as u64;
    format!("1/{denominator}")
}

/// Форматирует выдержку или заглушку `--`, если данных кадра ещё нет.
pub fn format_shutter_or_missing(exposure: Option<ExposureTime>) -> String {
    exposure.map_or_else(|| MISSING_VALUE_TEXT.to_owned(), format_shutter)
}

/// Форматирует значение ISO (`100`, `400`, `6400`).
pub fn format_iso(iso: Iso) -> String {
    iso.value().to_string()
}

/// Форматирует ISO или заглушку `--`, если данных кадра ещё нет.
pub fn format_iso_or_missing(iso: Option<Iso>) -> String {
    iso.map_or_else(|| MISSING_VALUE_TEXT.to_owned(), format_iso)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn shutter_ns(ns: u64) -> ExposureTime {
        ExposureTime::new(Duration::from_nanos(ns)).expect("выдержка")
    }

    fn shutter_ms(ms: u64) -> ExposureTime {
        ExposureTime::new(Duration::from_millis(ms)).expect("выдержка")
    }

    #[test]
    fn formats_key_shutter_stops_and_boundaries_cleanly() {
        assert_eq!(format_shutter(shutter_ns(100_000)), "1/10000");
        assert_eq!(format_shutter(shutter_ms(1)), "1/1000");
        assert_eq!(format_shutter(shutter_ns(16_666_667)), "1/60");
        assert_eq!(format_shutter(shutter_ms(50)), "1/20");
        assert_eq!(format_shutter(shutter_ms(250)), "1/4");
        assert_eq!(format_shutter(shutter_ms(300)), "0.3s");
        assert_eq!(format_shutter(shutter_ms(500)), "0.5s");
        assert_eq!(format_shutter(shutter_ms(601)), "0.6s");
        assert_eq!(format_shutter(shutter_ms(1_000)), "1s");
        assert_eq!(format_shutter(shutter_ms(960)), "1s");
        assert_eq!(format_shutter(shutter_ms(1_300)), "1.3s");
    }

    #[test]
    fn formats_iso_and_missing_placeholders() {
        assert_eq!(format_shutter_or_missing(None), "--");
        assert_eq!(format_iso_or_missing(None), "--");
        assert_eq!(format_iso(Iso::new(100).expect("ISO")), "100");
        assert_eq!(format_iso(Iso::new(6400).expect("ISO")), "6400");
    }
}
