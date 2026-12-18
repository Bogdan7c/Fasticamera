//! Имя сцены по часам телефона. Чистая функция: время приходит параметром, вывод детерминирован.
//!
//! Имя — это и каталог сцены, и основа имени файла журнала (≤ 48 байт, правило `raw_series::scene::SceneId`):
//! `ГГГГММДДTЧЧММССZ` по UTC (16 знаков). Перевод в местное время — забота человека, читающего сцену: телефон
//! не знает, в каком часовом поясе её будут разбирать.

/// Имя сцены по миллисекундам от эпохи Unix (UTC).
pub fn scene_name_at(unix_millis: i64) -> String {
    let seconds = unix_millis.div_euclid(1000);
    let days = seconds.div_euclid(SECONDS_PER_DAY);
    let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let hour = second_of_day / 3600;
    let minute = second_of_day % 3600 / 60;
    let second = second_of_day % 60;
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

const SECONDS_PER_DAY: i64 = 86_400;

/// Дата по числу дней от 1970-01-01 (алгоритм Говарда Хиннанта «civil_from_days»: григорианский календарь без
/// таблиц и без внешних крейтов).
fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    // Сдвиг начала отсчёта на 0000-03-01: високосный день оказывается в конце года.
    let shifted = days_since_epoch + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_start_is_the_first_second_of_1970() {
        assert_eq!(scene_name_at(0), "19700101T000000Z");
    }

    #[test]
    fn known_moment_is_named_correctly() {
        // 1_700_000_000 с — вторник 14 ноября 2023, 22:13:20 UTC.
        assert_eq!(scene_name_at(1_700_000_000_123), "20231114T221320Z");
    }

    #[test]
    fn leap_day_and_year_boundaries_are_calendar_correct() {
        // 2024-02-29 12:00:00 UTC.
        assert_eq!(scene_name_at(1_709_208_000_000), "20240229T120000Z");
        // 2026-12-31 23:59:59 UTC → следующая секунда — новый год.
        assert_eq!(scene_name_at(1_798_761_599_000), "20261231T235959Z");
        assert_eq!(scene_name_at(1_798_761_600_000), "20270101T000000Z");
    }

    #[test]
    fn moments_before_the_epoch_do_not_panic_or_go_negative_in_fields() {
        assert_eq!(scene_name_at(-1), "19691231T235959Z");
    }

    #[test]
    fn name_fits_the_scene_id_rules_and_the_journal_limit() {
        let name = scene_name_at(1_700_000_000_000);
        assert!(raw_series::scene::SceneId::new(name.clone()).is_ok());
        assert!(frame_journal::record::SceneJournalId::new(&name).is_ok());
    }
}
