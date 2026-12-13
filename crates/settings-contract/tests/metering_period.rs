//! Частота замера автоматики (FR39): границы 1…15, умолчание 4, имя в JSON, чтение старого файла, момент применения.
// Вспомогательные вызовы интеграционного теста: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use settings_contract::{
    AppSettings, ApplyMoment, DEFAULT_METERING_PERIOD, MAX_METERING_PERIOD, MIN_METERING_PERIOD, MeteringPeriod,
    MeteringPeriodError, SettingChange, SettingItem,
};

#[test]
fn every_value_from_one_to_fifteen_is_accepted_and_keeps_its_number() {
    for value in MIN_METERING_PERIOD..=MAX_METERING_PERIOD {
        let period = MeteringPeriod::try_from(value).expect("значение в диапазоне");
        assert_eq!(period.every_n_frames(), value);
        assert_eq!(u8::from(period), value);
        assert_eq!(period.is_every_frame(), value == 1, "только 1 — «каждый кадр»");
    }
}

#[test]
fn zero_and_sixteen_and_above_are_rejected_with_the_offending_number() {
    for bad in [0_u8, 16, 17, 100, u8::MAX] {
        assert_eq!(MeteringPeriod::try_from(bad), Err(MeteringPeriodError { value: bad }));
    }
    let message = MeteringPeriodError { value: 16 }.to_string();
    assert!(message.contains("16") && message.contains("1..=15"), "{message}");
}

#[test]
fn default_is_every_fourth_frame_as_before_the_setting_existed() {
    assert_eq!(MeteringPeriod::default().every_n_frames(), 4);
    assert_eq!(MeteringPeriod::DEFAULT.every_n_frames(), DEFAULT_METERING_PERIOD);
    assert_eq!(AppSettings::default().advanced.metering_period, MeteringPeriod::DEFAULT);
    assert!(MeteringPeriod::EVERY_FRAME.is_every_frame());
}

#[test]
fn the_period_is_stored_as_a_plain_number_and_an_invalid_number_is_a_form_error() {
    let mut settings = AppSettings::default();
    settings.advanced.metering_period = MeteringPeriod::try_from(15).expect("15 допустимо");
    let value = serde_json::to_value(&settings).expect("сериализация");
    // Число лежит в файле владельца: менять форму без миграции нельзя.
    assert_eq!(value["advanced"]["metering_period"], 15);
    let back: AppSettings = serde_json::from_value(value).expect("чтение");
    assert_eq!(back.advanced.metering_period.every_n_frames(), 15);

    for bad in [0, 16, 300] {
        let broken = serde_json::json!({ "advanced": { "metering_period": bad } });
        assert!(
            serde_json::from_value::<AppSettings>(broken).is_err(),
            "недопустимое значение {bad} — ошибка формы, как у соседних настроек"
        );
    }
}

#[test]
fn old_file_without_the_field_reads_with_the_default_and_keeps_the_neighbours() {
    let old_file = r#"{ "advanced": { "jpeg_quality": 90, "metering": "phone" } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(settings.advanced.metering_period, MeteringPeriod::DEFAULT);
    assert_eq!(settings.advanced.jpeg_quality.value(), 90, "соседи не потеряны");
    assert_eq!(settings.advanced.metering, settings_contract::MeteringOwner::Phone);
}

#[test]
fn the_change_reports_its_item_and_applies_immediately() {
    let change = SettingChange::MeteringPeriod(MeteringPeriod::EVERY_FRAME);
    assert_eq!(change.item(), SettingItem::MeteringPeriod);
    assert_eq!(
        SettingItem::MeteringPeriod.apply_moment(),
        ApplyMoment::Immediately,
        "период замера действует на работающем видоискателе"
    );
    assert_eq!(
        SettingItem::Metering.apply_moment(),
        ApplyMoment::NextLaunch,
        "владелец замера по-прежнему со следующего запуска: соседний пункт не задет"
    );
}
