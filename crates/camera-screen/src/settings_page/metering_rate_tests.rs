//! Частота замера автоматики на странице «Advanced» и её подстраница (FR39): страница как данные по снимку настроек,
//! варианты из конфига, честные подписи и проверка списка.

use settings_contract::{AppSettings, MeteringOwner, MeteringPeriod, PersistenceState, SettingChange, SettingItem};
use ui_kit::list::{CheckState, RowAccessory};

use super::content_tests::{checked_labels, row, rows, simple};
use super::{PageContent, PageInputs, RowIntent, SettingsPageConfig, SettingsPageConfigError, build_page};
use crate::settings_view::SettingsPage;

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

fn settings_with(value: u8) -> AppSettings {
    let mut settings = AppSettings::default();
    settings.advanced.metering_period = period(value);
    settings
}

fn choice_page(settings: &AppSettings, config: &SettingsPageConfig) -> PageContent {
    build_page(
        SettingsPage::Choice(SettingItem::MeteringPeriod),
        Some(SettingsPage::Advanced),
        &PageInputs {
            settings,
            persistence: &PersistenceState::Saved,
            warnings: &[],
            presets: &[],
            video_facts: &crate::video::VideoFacts::default(),
            saf_notice: None,
            numeric_notice: None,
            config,
        },
    )
}

#[test]
fn the_advanced_page_shows_the_metering_rate_right_under_the_metering_owner() {
    let content = simple(SettingsPage::Advanced, &AppSettings::default());

    let rate = row(&content, "Metering rate");
    assert_eq!(
        rate.value.as_deref(),
        Some("Every 4 frames"),
        "умолчание — каждый 4-й кадр"
    );
    assert_eq!(
        rate.intent,
        RowIntent::Open(SettingsPage::Choice(SettingItem::MeteringPeriod))
    );
    let group_of = |label: &str| {
        content
            .groups
            .iter()
            .position(|group| group.rows.iter().any(|row| row.label == label))
            .expect("группа со строкой есть")
    };
    assert_eq!(
        group_of("Metering rate"),
        group_of("Metering") + 1,
        "сразу после владельца замера"
    );
    // Владелец замера вступает в силу со следующего запуска, частота — сразу: подсказка не должна врать про вторую.
    let owner_footnote = content.groups[group_of("Metering")].footnote.as_deref();
    assert_eq!(
        owner_footnote,
        Some("Applies on next launch."),
        "у владельца подсказка осталась"
    );
    assert_eq!(
        content.groups[group_of("Metering rate")].footnote,
        None,
        "у частоты её нет"
    );
}

#[test]
fn the_row_is_hidden_while_the_phones_metering_is_chosen_and_follows_the_chosen_setting() {
    let phone = |period: u8| {
        let mut settings = settings_with(period);
        settings.advanced.metering = MeteringOwner::Phone;
        simple(SettingsPage::Advanced, &settings)
    };
    let hidden = phone(4);
    assert!(
        rows(&hidden).iter().all(|row| row.label != "Metering rate"),
        "при замере телефона строки нет: частота ничего бы не меняла"
    );
    let ours = simple(SettingsPage::Advanced, &settings_with(4));
    assert_eq!(
        ours.groups.len(),
        hidden.groups.len() + 1,
        "при нашем замере добавляется ровно одна группа, остальное то же"
    );
    // Значение частоты при скрытой строке не теряется: вернули наш замер — строка снова показывает выбранное.
    let mut back = settings_with(9);
    back.advanced.metering = MeteringOwner::Ours;
    let content = simple(SettingsPage::Advanced, &back);
    assert_eq!(row(&content, "Metering rate").value.as_deref(), Some("Every 9 frames"));
    // Остальные строки страницы при замере телефона на месте.
    for label in ["JPEG quality", "Lens shading", "Metering", "Photo folder"] {
        assert!(rows(&hidden).iter().any(|row| row.label == label), "{label}");
    }
}

#[test]
fn the_row_value_names_every_frame_and_the_period_in_frames() {
    let value_of = |period: u8| {
        let content = simple(SettingsPage::Advanced, &settings_with(period));
        row(&content, "Metering rate").value.clone().expect("значение есть")
    };
    assert_eq!(value_of(1), "Every frame");
    assert_eq!(value_of(2), "Every 2 frames");
    assert_eq!(value_of(15), "Every 15 frames");
}

#[test]
fn the_choice_page_lists_one_to_fifteen_checks_the_snapshot_value_and_sends_the_matching_change() {
    let content = choice_page(&settings_with(6), &SettingsPageConfig::default());

    assert_eq!(content.title, "Metering rate");
    assert_eq!(content.back_label, "Advanced");
    let rows = rows(&content);
    assert_eq!(rows.len(), 15);
    assert_eq!(rows[0].label, "Every frame");
    assert_eq!(rows[1].label, "Every 2 frames");
    assert_eq!(rows[14].label, "Every 15 frames");
    assert_eq!(
        checked_labels(&content),
        ["Every 6 frames"],
        "галочка следует за снимком"
    );
    for (index, row) in rows.iter().enumerate() {
        let expected = period(u8::try_from(index + 1).expect("до 15"));
        assert_eq!(
            row.intent,
            RowIntent::Choose(SettingChange::MeteringPeriod(expected)),
            "{}",
            row.label
        );
        assert_eq!(
            row.accessory,
            RowAccessory::Check(if expected == period(6) {
                CheckState::Checked
            } else {
                CheckState::Unchecked
            })
        );
    }
    let footnote = content.groups[0].footnote.as_deref().expect("пояснение есть");
    assert!(footnote.contains("auto exposure"), "{footnote}");
    assert!(!footnote.contains("next launch"), "частота действует сразу: {footnote}");
}

#[test]
fn the_choice_list_comes_from_the_config_and_a_stored_value_outside_it_is_kept_on_screen() {
    let config: SettingsPageConfig =
        serde_json::from_str(r#"{"metering_period_choices":[1,4,8]}"#).expect("конфиг с другим списком");
    assert_eq!(config.validate(), Ok(()));

    let in_list = choice_page(&settings_with(8), &config);
    let labels: Vec<_> = rows(&in_list).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["Every frame", "Every 4 frames", "Every 8 frames"]);
    assert_eq!(checked_labels(&in_list), ["Every 8 frames"]);

    // В файле лежит 6, а конфиг его не предлагает: строка не пропадает и стоит на своём месте.
    let outside = choice_page(&settings_with(6), &config);
    let labels: Vec<_> = rows(&outside).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(
        labels,
        ["Every frame", "Every 4 frames", "Every 6 frames", "Every 8 frames"]
    );
    assert_eq!(checked_labels(&outside), ["Every 6 frames"]);
}

#[test]
fn the_texts_come_from_the_config_data() {
    let config: SettingsPageConfig = serde_json::from_str(
        r#"{"text":{"items":{"metering_period":"Rate"},"values":{"metering_every_frame":"Always","metering_every_n_frames":"1/{n}"}}}"#,
    )
    .expect("конфиг с другими текстами");
    assert_eq!(config.validate(), Ok(()));
    let content = choice_page(&settings_with(3), &config);
    assert_eq!(content.title, "Rate");
    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).take(3).collect();
    assert_eq!(labels, ["Always", "1/2", "1/3"]);
}

#[test]
fn a_broken_choice_list_or_template_is_refused_with_its_own_error() {
    let with_choices = |choices: Vec<u8>| SettingsPageConfig {
        metering_period_choices: choices,
        ..SettingsPageConfig::default()
    };
    assert_eq!(SettingsPageConfig::default().validate(), Ok(()));
    assert_eq!(
        with_choices(vec![]).validate(),
        Err(SettingsPageConfigError::EmptyMeteringPeriodChoices)
    );
    assert!(matches!(
        with_choices(vec![0, 4]).validate(),
        Err(SettingsPageConfigError::MeteringPeriodChoice(_))
    ));
    assert!(matches!(
        with_choices(vec![4, 16]).validate(),
        Err(SettingsPageConfigError::MeteringPeriodChoice(_))
    ));
    assert_eq!(
        with_choices(vec![8, 4]).validate(),
        Err(SettingsPageConfigError::MeteringPeriodChoicesNotIncreasing { previous: 8, next: 4 })
    );
    assert_eq!(
        with_choices(vec![1, 2, 8]).validate(),
        Err(SettingsPageConfigError::MeteringPeriodDefaultNotChoosable { default: 4 })
    );
    let no_placeholder: SettingsPageConfig =
        serde_json::from_str(r#"{"text":{"values":{"metering_every_n_frames":"Often"}}}"#).expect("конфиг читается");
    assert_eq!(
        no_placeholder.validate(),
        Err(SettingsPageConfigError::MeteringTemplateWithoutPlaceholder)
    );
}
