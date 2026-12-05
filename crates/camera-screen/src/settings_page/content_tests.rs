//! Тесты модели страницы настроек: что она показывает по снимку и что отправляет по нажатию (без сцены и GPU).

use settings_contract::{
    AppSettings, EvStep, FlickerProtection, Haptics, LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting,
    PersistenceState, PhotoFormat, SaveRefusal, SettingChange, SettingItem, SettingsWarning, StartupPreset,
    TimerSeconds, TimerSlotsDraft, UserPresetKey,
};
use ui_kit::list::{CheckState, RowAccessory, SwitchState};

use super::{PageContent, PageInputs, RowContent, RowIntent, SettingsPageConfig, ToggleTarget, build_page};
use crate::settings_view::SettingsPage;

fn page_of(
    page: SettingsPage,
    settings: &AppSettings,
    persistence: &PersistenceState,
    warnings: &[SettingsWarning],
    presets: &[look_contract::PresetEntry],
) -> PageContent {
    let config = SettingsPageConfig::default();
    build_page(
        page,
        (page != SettingsPage::Main).then_some(SettingsPage::Main),
        &PageInputs {
            settings,
            persistence,
            warnings,
            presets,
            config: &config,
        },
    )
}

fn simple(page: SettingsPage, settings: &AppSettings) -> PageContent {
    page_of(page, settings, &PersistenceState::Saved, &[], &[])
}

fn rows(content: &PageContent) -> Vec<&RowContent> {
    content.groups.iter().flat_map(|group| group.rows.iter()).collect()
}

fn row<'a>(content: &'a PageContent, label: &str) -> &'a RowContent {
    rows(content)
        .into_iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| {
            panic!(
                "строки «{label}» нет: {:?}",
                rows(content).iter().map(|r| &r.label).collect::<Vec<_>>()
            )
        })
}

fn checked_labels(content: &PageContent) -> Vec<&str> {
    rows(content)
        .into_iter()
        .filter(|row| row.accessory == RowAccessory::Check(CheckState::Checked))
        .map(|row| row.label.as_str())
        .collect()
}

fn seconds(value: u8) -> TimerSeconds {
    TimerSeconds::try_from(value).expect("допустимые секунды")
}

#[test]
fn the_main_page_has_the_groups_of_the_approved_layout_in_order() {
    let content = simple(SettingsPage::Main, &AppSettings::default());

    let captions: Vec<_> = content.groups.iter().map(|group| group.caption.as_deref()).collect();
    assert_eq!(
        captions,
        [
            Some("Photo"),
            Some("Exposure"),
            Some("White balance"),
            Some("Look"),
            Some("Timer"),
            Some("Preserve settings"),
            Some("Feedback"),
            None,
            None
        ]
    );
    assert_eq!(content.title, "Settings");
    assert_eq!(content.back_label, "Camera");
    assert_eq!(row(&content, "Denoise").intent, RowIntent::Open(SettingsPage::Denoise));
    assert_eq!(
        row(&content, "Advanced").intent,
        RowIntent::Open(SettingsPage::Advanced)
    );
}

#[test]
fn rows_show_the_snapshot_values_and_footnotes_follow_the_apply_moment() {
    let mut settings = AppSettings::default();
    settings.photo.format = PhotoFormat::Jpeg;
    settings.exposure.ev_step = EvStep::Half;
    settings.exposure.flicker = FlickerProtection::Mains50Hz;
    settings.timer = settings_contract::TimerSlots::try_from(TimerSlotsDraft {
        short: seconds(2),
        medium: seconds(5),
        long: seconds(20),
    })
    .expect("порядок верный");

    let content = simple(SettingsPage::Main, &settings);

    assert_eq!(row(&content, "Format").value.as_deref(), Some("JPEG"));
    assert_eq!(row(&content, "EV step").value.as_deref(), Some("1/2"));
    assert_eq!(row(&content, "Flicker protection").value.as_deref(), Some("50 Hz"));
    assert_eq!(row(&content, "Slots").value.as_deref(), Some("2 · 5 · 20 s"));
    let photo = &content.groups[0];
    assert_eq!(photo.footnote.as_deref(), Some("Applies from the next shot."));
    let look = &content.groups[3];
    assert_eq!(look.footnote.as_deref(), Some("Applies on next launch."));
    assert!(
        content.groups[1].footnote.is_none(),
        "у «Exposure» всё действует сразу — пояснения нет"
    );
}

#[test]
fn switch_rows_follow_the_snapshot_and_a_tap_asks_for_the_opposite_position() {
    let mut settings = AppSettings::default();
    settings.feedback.haptics = Haptics::Off;
    settings.preserve.raw = settings_contract::Preserve::Keep;

    let content = simple(SettingsPage::Main, &settings);

    assert_eq!(
        row(&content, "Haptics").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
    assert_eq!(row(&content, "RAW").accessory, RowAccessory::Switch(SwitchState::On));
    let RowIntent::Toggle(target) = row(&content, "Haptics").intent else {
        panic!("переключатель");
    };
    assert_eq!(target, ToggleTarget::Haptics);
    assert_eq!(target.change_for(SwitchState::On), SettingChange::Haptics(Haptics::On));
    assert_eq!(
        ToggleTarget::PreserveExposure.change_for(SwitchState::On),
        SettingChange::PreserveExposure(settings_contract::Preserve::Keep)
    );
    assert_eq!(
        ToggleTarget::MirrorFront.change_for(SwitchState::Off),
        SettingChange::MirrorFront(settings_contract::FrontMirror::AsSensor)
    );
}

#[test]
fn a_choice_page_checks_the_snapshot_value_and_a_tap_requests_the_change() {
    let mut settings = AppSettings::default();
    settings.exposure.flicker = FlickerProtection::Mains60Hz;

    let content = simple(SettingsPage::Choice(SettingItem::Flicker), &settings);

    assert_eq!(
        checked_labels(&content),
        ["60 Hz"],
        "галочка у значения снимка, а не у нажатого"
    );
    assert_eq!(
        row(&content, "50 Hz").intent,
        RowIntent::Choose(SettingChange::Flicker(FlickerProtection::Mains50Hz))
    );
    assert_eq!(content.title, "Flicker protection");
    assert_eq!(content.back_label, "Settings");
    let footnote = content.groups[0].footnote.as_deref().expect("пояснение");
    assert!(footnote.contains("mains"), "{footnote}");
}

#[test]
fn a_choice_page_of_a_next_launch_item_names_the_moment_in_its_footnote() {
    let content = simple(SettingsPage::Choice(SettingItem::Metering), &AppSettings::default());
    let footnote = content.groups[0].footnote.as_deref().expect("пояснение");
    assert!(footnote.ends_with("Applies on next launch."), "{footnote}");
    assert_eq!(content.back_label, "Settings");
}

#[test]
fn a_quality_value_missing_from_the_list_still_gets_its_own_checked_row() {
    let mut settings = AppSettings::default();
    settings.photo.heif_quality = settings_contract::EncoderQuality::try_from(92).expect("качество");

    let content = simple(SettingsPage::Choice(SettingItem::HeifQuality), &settings);

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["70", "80", "85", "90", "92", "95", "100"]);
    assert_eq!(checked_labels(&content), ["92"]);
}

#[test]
fn the_timer_page_never_offers_a_value_that_breaks_the_order() {
    let content = simple(SettingsPage::Choice(SettingItem::TimerSlots), &AppSettings::default());

    // Слоты 3 · 5 · 10: короткий — только меньше 5; средний — между 3 и 10; длинный — только больше 5.
    let per_group: Vec<Vec<&str>> = content
        .groups
        .iter()
        .map(|group| group.rows.iter().map(|row| row.label.as_str()).collect())
        .collect();
    assert_eq!(per_group[0], ["2 s", "3 s"]);
    assert_eq!(per_group[1], ["5 s"]);
    assert_eq!(per_group[2], ["10 s", "15 s", "20 s", "30 s"]);
    // Любая отправляемая строка даёт строго возрастающие слоты (владелец не отвергнет).
    for row in rows(&content) {
        let RowIntent::Choose(SettingChange::TimerSlots(draft)) = row.intent else {
            panic!("строка слота должна просить TimerSlots: {:?}", row.intent);
        };
        assert!(settings_contract::TimerSlots::try_from(draft).is_ok(), "{draft:?}");
    }
    assert_eq!(checked_labels(&content), ["3 s", "5 s", "10 s"]);
}

#[test]
fn the_timer_page_adapts_to_the_other_two_slots() {
    let settings = AppSettings {
        timer: settings_contract::TimerSlots::try_from(TimerSlotsDraft {
            short: seconds(10),
            medium: seconds(15),
            long: seconds(30),
        })
        .expect("порядок"),
        ..AppSettings::default()
    };

    let content = simple(SettingsPage::Choice(SettingItem::TimerSlots), &settings);

    let first: Vec<_> = content.groups[0].rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(first, ["2 s", "3 s", "5 s", "10 s"]);
    let last: Vec<_> = content.groups[2].rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(last, ["20 s", "30 s"]);
}

#[test]
fn the_startup_preset_page_lists_last_used_builtins_and_user_presets_from_the_look_facts() {
    let facts = crate::look_test_support::look_facts();
    let mut settings = AppSettings::default();
    settings.look.startup = StartupPreset::User(UserPresetKey(crate::look_test_support::SUNSET.0));

    let content = page_of(
        SettingsPage::Choice(SettingItem::StartupPreset),
        &settings,
        &PersistenceState::Saved,
        &[],
        &facts.presets,
    );

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["Last used", "Honest", "As Eye", "Sunset", "Night"]);
    assert_eq!(checked_labels(&content), ["Sunset"]);
    assert_eq!(
        row(&content, "Night").intent,
        RowIntent::Choose(SettingChange::StartupPreset(StartupPreset::User(UserPresetKey(
            crate::look_test_support::NIGHT.0
        ))))
    );
    assert_eq!(
        row(&content, "Honest").intent,
        RowIntent::Choose(SettingChange::StartupPreset(StartupPreset::Builtin(
            settings_contract::BuiltinLook::Honest
        )))
    );
    assert_eq!(
        row(&content, "Last used").intent,
        RowIntent::Choose(SettingChange::StartupPreset(StartupPreset::LastUsed))
    );
}

#[test]
fn the_main_page_names_the_startup_preset_from_the_look_facts() {
    let facts = crate::look_test_support::look_facts();
    let mut settings = AppSettings::default();
    settings.look.startup = StartupPreset::User(UserPresetKey(crate::look_test_support::NIGHT.0));

    let content = page_of(
        SettingsPage::Main,
        &settings,
        &PersistenceState::Saved,
        &[],
        &facts.presets,
    );
    assert_eq!(row(&content, "Startup preset").value.as_deref(), Some("Night"));

    let without_facts = page_of(SettingsPage::Main, &settings, &PersistenceState::Saved, &[], &[]);
    assert_eq!(
        row(&without_facts, "Startup preset").value.as_deref(),
        Some("Unavailable"),
        "пресета нет среди известных — честное «недоступен», а не молчание"
    );
}

#[test]
fn the_notice_group_appears_only_when_there_is_something_to_say() {
    let calm = simple(SettingsPage::Main, &AppSettings::default());
    assert_eq!(
        calm.groups[0].caption.as_deref(),
        Some("Photo"),
        "предупреждений нет — группы Notice нет"
    );

    let warnings = [SettingsWarning::SaveFailed {
        reason: "disk".to_owned(),
    }];
    let persistence = PersistenceState::SavesRefused(SaveRefusal::ReadFailed);
    let content = page_of(
        SettingsPage::Main,
        &AppSettings::default(),
        &persistence,
        &warnings,
        &[],
    );

    assert_eq!(content.groups[0].caption.as_deref(), Some("Notice"));
    assert_eq!(content.groups[0].rows[0].label, "Changes are not saved");
    assert_eq!(content.groups[0].rows[0].intent, RowIntent::Inert);
    assert!(content.groups[0].footnote.is_some());
    assert_eq!(
        content.groups[1].caption, None,
        "подпись «Notice» одна, у первой группы"
    );
    assert_eq!(content.groups[1].rows[0].label, "Settings were not saved");
    assert_eq!(content.groups[2].caption.as_deref(), Some("Photo"));
}

#[test]
fn the_advanced_page_has_quality_shading_metering_and_folder() {
    let content = simple(SettingsPage::Advanced, &AppSettings::default());

    assert_eq!(row(&content, "JPEG quality").value.as_deref(), Some("95"));
    assert_eq!(row(&content, "Lens shading").value.as_deref(), Some("100%"));
    assert_eq!(row(&content, "Metering").value.as_deref(), Some("Ours"));
    assert_eq!(row(&content, "Photo folder").value.as_deref(), Some("DCIM/Camera"));
    assert_eq!(content.back_label, "Settings");
    let shading = page_of(
        SettingsPage::Choice(SettingItem::LensShading),
        &AppSettings::default(),
        &PersistenceState::Saved,
        &[],
        &[],
    );
    let labels: Vec<_> = rows(&shading).iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["Off", "25%", "50%", "75%", "100%"]);
}

#[test]
fn every_choice_item_has_a_page_with_rows_and_switch_items_have_none() {
    for item in SettingsPage::CHOICE_ITEMS {
        let content = simple(SettingsPage::Choice(item), &AppSettings::default());
        assert!(!rows(&content).is_empty(), "{item:?}: пустая подстраница");
        assert_eq!(
            rows(&content).len(),
            checked_row_count(&content),
            "{item:?}: у каждой строки выбора есть галочка-аксессуар"
        );
        assert!(!content.title.is_empty(), "{item:?}: нет заголовка");
    }
    for item in [SettingItem::Haptics, SettingItem::MirrorFront, SettingItem::Grid] {
        assert!(!SettingsPage::Choice(item).exists(), "{item:?}");
    }
}

fn checked_row_count(content: &PageContent) -> usize {
    rows(content)
        .into_iter()
        .filter(|row| matches!(row.accessory, RowAccessory::Check(_)))
        .count()
}

#[test]
fn same_layout_ignores_switch_positions_but_not_texts() {
    let off = simple(SettingsPage::Main, &AppSettings::default());
    let mut toggled_settings = AppSettings::default();
    toggled_settings.feedback.haptics = Haptics::Off;
    let toggled = simple(SettingsPage::Main, &toggled_settings);
    assert!(
        off.same_layout_as(&toggled),
        "положение переключателя — не повод перестраивать группы"
    );

    let mut renamed_settings = AppSettings::default();
    renamed_settings.photo.format = PhotoFormat::Jpeg;
    let renamed = simple(SettingsPage::Main, &renamed_settings);
    assert!(
        !off.same_layout_as(&renamed),
        "значение в строке изменилось — раскладка другая"
    );
}

/// Главная страница с заданным конфигом (остальное — как у [`simple`]).
fn main_page_with(config: &SettingsPageConfig, settings: &AppSettings) -> PageContent {
    build_page(
        SettingsPage::Main,
        None,
        &PageInputs {
            settings,
            persistence: &PersistenceState::Saved,
            warnings: &[],
            presets: &[],
            config,
        },
    )
}

fn photo_labels(content: &PageContent) -> Vec<&str> {
    let photo = content
        .groups
        .iter()
        .find(|group| group.caption.as_deref() == Some("Photo"))
        .expect("группа Photo");
    photo.rows.iter().map(|row| row.label.as_str()).collect()
}

#[test]
fn by_default_the_photo_group_hides_heif_quality_because_the_phone_encoder_ignores_it() {
    // 16x: аппаратный кодер HEIC телефона не слушает качество, переключателей без поведения нет (решение 351).
    let content = simple(SettingsPage::Main, &AppSettings::default());

    assert_eq!(photo_labels(&content), ["Format", "DNG", "Mirror front camera"]);
    assert!(
        rows(&content)
            .iter()
            .all(|row| row.intent != RowIntent::Open(SettingsPage::Choice(SettingItem::HeifQuality))),
        "на подстраницу качества HEIF не ведёт ни одна строка"
    );
    // Сноска считается по показанным пунктам: формат и зеркало оба «со следующего снимка».
    let photo = &content.groups[0];
    assert_eq!(photo.footnote.as_deref(), Some("Applies from the next shot."));
}

#[test]
fn the_heif_quality_row_comes_back_with_one_config_value_and_leads_to_its_page() {
    let config = SettingsPageConfig {
        heif_quality_row: super::HeifQualityRow::Shown,
        ..SettingsPageConfig::default()
    };
    let mut settings = AppSettings::default();
    settings.photo.heif_quality = settings_contract::EncoderQuality::try_from(80).expect("качество");

    let content = main_page_with(&config, &settings);

    assert_eq!(
        photo_labels(&content),
        ["Format", "DNG", "HEIF quality", "Mirror front camera"]
    );
    let quality = row(&content, "HEIF quality");
    assert_eq!(quality.value.as_deref(), Some("80"), "значение — из снимка настроек");
    assert_eq!(
        quality.intent,
        RowIntent::Open(SettingsPage::Choice(SettingItem::HeifQuality))
    );
    assert_eq!(
        content.groups[0].footnote.as_deref(),
        Some("Applies from the next shot.")
    );
}

#[test]
fn the_heif_quality_row_visibility_is_read_from_config_data() {
    // Строку возвращает правка данных, а не кода: значение читается из JSON конфига экрана.
    let shown: SettingsPageConfig =
        serde_json::from_str(r#"{"heif_quality_row":"shown"}"#).expect("конфиг с видимой строкой");
    let hidden: SettingsPageConfig =
        serde_json::from_str(r#"{"heif_quality_row":"hidden"}"#).expect("конфиг со скрытой строкой");

    assert_eq!(shown.heif_quality_row, super::HeifQualityRow::Shown);
    assert_eq!(hidden.heif_quality_row, super::HeifQualityRow::Hidden);
    assert_eq!(
        SettingsPageConfig::default().heif_quality_row,
        super::HeifQualityRow::Hidden
    );
    assert!(serde_json::from_str::<SettingsPageConfig>(r#"{"heif_quality_row":"maybe"}"#).is_err());
}

fn recorder_config() -> SettingsPageConfig {
    SettingsPageConfig {
        recorder_rows: super::RecorderRows::Shown,
        ..SettingsPageConfig::default()
    }
}

#[test]
fn by_default_the_main_page_has_no_recorder_group_and_the_layout_is_unchanged() {
    let content = simple(SettingsPage::Main, &AppSettings::default());
    let captions: Vec<_> = content.groups.iter().map(|group| group.caption.as_deref()).collect();
    assert_eq!(
        captions,
        [
            Some("Photo"),
            Some("Exposure"),
            Some("White balance"),
            Some("Look"),
            Some("Timer"),
            Some("Preserve settings"),
            Some("Feedback"),
            None,
            None
        ]
    );
    assert!(
        rows(&content)
            .iter()
            .all(|row| row.intent != RowIntent::Open(SettingsPage::Choice(SettingItem::SeriesLength)))
    );
}

#[test]
fn the_recorder_group_shows_current_length_before_the_advanced_entry() {
    let mut settings = AppSettings::default();
    settings.recorder.series_length = settings_contract::SeriesLength::FiveSeconds;

    let content = main_page_with(&recorder_config(), &settings);

    let captions: Vec<_> = content.groups.iter().map(|group| group.caption.as_deref()).collect();
    assert_eq!(captions[captions.len() - 2], Some("Recorder"));
    assert_eq!(captions[captions.len() - 1], None, "вход на Advanced остался последним");
    let length = row(&content, "Series length");
    assert_eq!(length.value.as_deref(), Some("5 s"));
    assert_eq!(
        length.intent,
        RowIntent::Open(SettingsPage::Choice(SettingItem::SeriesLength))
    );
}

#[test]
fn the_series_length_subpage_offers_three_choices_and_sends_the_change() {
    let mut settings = AppSettings::default();
    settings.recorder.series_length = settings_contract::SeriesLength::OneSecond;
    assert!(SettingsPage::Choice(SettingItem::SeriesLength).exists());

    let content = simple(SettingsPage::Choice(SettingItem::SeriesLength), &settings);

    assert_eq!(content.title, "Series length");
    assert_eq!(
        rows(&content).iter().map(|row| row.label.as_str()).collect::<Vec<_>>(),
        ["1 s", "3 s", "5 s"]
    );
    assert_eq!(checked_labels(&content), ["1 s"]);
    assert_eq!(
        row(&content, "5 s").intent,
        RowIntent::Choose(SettingChange::SeriesLength(
            settings_contract::SeriesLength::FiveSeconds
        ))
    );
    let footnote = content.groups[0].footnote.as_deref().expect("пояснение");
    assert!(footnote.contains("gaps") && footnote.ends_with("Applies from the next shot."));
}

#[test]
fn the_recorder_rows_visibility_is_read_from_config_data() {
    let shown: SettingsPageConfig = serde_json::from_str(r#"{"recorder_rows":"shown"}"#).expect("конфиг");
    assert_eq!(shown.recorder_rows, super::RecorderRows::Shown);
    assert_eq!(SettingsPageConfig::default().recorder_rows, super::RecorderRows::Hidden);
    assert!(serde_json::from_str::<SettingsPageConfig>(r#"{"recorder_rows":"maybe"}"#).is_err());
}

#[test]
fn exposure_group_shows_low_light_rows_and_hides_iso_limit_under_shutter_first() {
    let mut settings = AppSettings::default();
    let main = simple(SettingsPage::Main, &settings);
    assert_eq!(row(&main, "Low-light FPS").value.as_deref(), Some("Keep 60 fps"));
    assert_eq!(row(&main, "60 fps ISO limit").value.as_deref(), Some("800"));
    assert_eq!(row(&main, "Max auto shutter").value.as_deref(), Some("1/20 s (20 fps)"));

    // При ShutterFirst строка порога ISO скрыта, но «Max auto shutter» остаётся видна.
    settings.exposure.low_light_priority = LowLightPrioritySetting::ShutterFirst;
    let shutter_first = simple(SettingsPage::Main, &settings);
    assert_eq!(
        row(&shutter_first, "Low-light FPS").value.as_deref(),
        Some("Longer shutter")
    );
    assert_eq!(
        row(&shutter_first, "Max auto shutter").value.as_deref(),
        Some("1/20 s (20 fps)")
    );
    assert!(
        rows(&shutter_first)
            .iter()
            .all(|entry| entry.label != "60 fps ISO limit")
    );
}

#[test]
fn low_light_subpages_offer_expected_choices_and_send_changes() {
    assert!(SettingsPage::Choice(SettingItem::LowLightPriority).exists());
    assert!(SettingsPage::Choice(SettingItem::LowLightIsoThreshold).exists());
    assert!(SettingsPage::Choice(SettingItem::LowLightMaxShutter).exists());

    let mut settings = AppSettings::default();
    let priority_page = simple(SettingsPage::Choice(SettingItem::LowLightPriority), &settings);
    assert_eq!(
        rows(&priority_page)
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>(),
        ["Keep 60 fps", "Longer shutter"]
    );
    assert_eq!(checked_labels(&priority_page), ["Keep 60 fps"]);
    assert_eq!(
        row(&priority_page, "Longer shutter").intent,
        RowIntent::Choose(SettingChange::LowLightPriority(LowLightPrioritySetting::ShutterFirst))
    );

    settings.exposure.low_light_iso_threshold = LowLightIsoThreshold::Iso1600;
    let iso_page = simple(SettingsPage::Choice(SettingItem::LowLightIsoThreshold), &settings);
    assert_eq!(
        rows(&iso_page)
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>(),
        ["200", "400", "800", "1600"]
    );
    assert_eq!(checked_labels(&iso_page), ["1600"]);
    assert_eq!(
        row(&iso_page, "400").intent,
        RowIntent::Choose(SettingChange::LowLightIsoThreshold(LowLightIsoThreshold::Iso400))
    );

    settings.exposure.low_light_max_shutter = LowLightMaxShutter::Fps10;
    let shutter_page = simple(SettingsPage::Choice(SettingItem::LowLightMaxShutter), &settings);
    assert_eq!(
        rows(&shutter_page)
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>(),
        [
            "1/30 s (30 fps)",
            "1/20 s (20 fps)",
            "1/15 s (15 fps)",
            "1/10 s (10 fps)",
            "1/5 s (5 fps)"
        ]
    );
    assert_eq!(checked_labels(&shutter_page), ["1/10 s (10 fps)"]);
    assert_eq!(
        row(&shutter_page, "1/5 s (5 fps)").intent,
        RowIntent::Choose(SettingChange::LowLightMaxShutter(LowLightMaxShutter::Fps5))
    );
}

#[test]
fn denoise_subsection_separates_preview_and_photo_modes_and_hides_alignment_only_when_both_off() {
    use settings_contract::{ApplyMoment, DenoiseModeSetting, ImageAlignmentSetting};

    assert!(SettingsPage::Denoise.exists());
    assert!(SettingsPage::Choice(SettingItem::DenoisePreviewMode).exists());
    assert!(SettingsPage::Choice(SettingItem::DenoisePhotoMode).exists());
    assert!(!SettingsPage::Choice(SettingItem::DenoiseImageAlignment).exists());
    assert_eq!(SettingItem::DenoisePreviewMode.apply_moment(), ApplyMoment::Immediately);
    assert_eq!(SettingItem::DenoisePhotoMode.apply_moment(), ApplyMoment::NextShot);

    // По умолчанию (DN114/DN104): Preview = Chroma 3×3, Photo = Bilateral 3×3, Image alignment = On.
    let mut settings = AppSettings::default();
    let page_default = simple(SettingsPage::Denoise, &settings);
    assert_eq!(page_default.title, "Denoise");
    assert_eq!(
        row(&page_default, "Preview & video").value.as_deref(),
        Some("Chroma 3×3")
    );
    assert_eq!(row(&page_default, "Photo").value.as_deref(), Some("Bilateral 3×3"));
    assert_eq!(
        row(&page_default, "Image alignment").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&page_default, "Image alignment").intent,
        RowIntent::Toggle(ToggleTarget::DenoiseImageAlignment)
    );

    // Если выключен только один режим — строка Image alignment остаётся видимой.
    settings.denoise.preview_mode = DenoiseModeSetting::Off;
    settings.denoise.image_alignment = ImageAlignmentSetting::Off;
    let page_photo_only = simple(SettingsPage::Denoise, &settings);
    assert_eq!(row(&page_photo_only, "Preview & video").value.as_deref(), Some("Off"));
    assert_eq!(row(&page_photo_only, "Photo").value.as_deref(), Some("Bilateral 3×3"));
    assert_eq!(
        row(&page_photo_only, "Image alignment").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );

    // Оба Off: строка Image alignment скрыта.
    settings.denoise.photo_mode = DenoiseModeSetting::Off;
    let page_all_off = simple(SettingsPage::Denoise, &settings);
    assert!(
        rows(&page_all_off).iter().all(|r| r.label != "Image alignment"),
        "при обоих выключенных режимах строка Image alignment должна быть скрыта"
    );

    // Подстраница выбора превью/видео: все 5 вариантов.
    let preview_choice = simple(SettingsPage::Choice(SettingItem::DenoisePreviewMode), &settings);
    assert_eq!(
        rows(&preview_choice)
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        ["Off", "Chroma 3×3", "Bilateral 3×3", "Chroma 5×5", "Bilateral 5×5"]
    );
    assert_eq!(checked_labels(&preview_choice), ["Off"]);
    assert_eq!(
        row(&preview_choice, "Chroma 3×3").intent,
        RowIntent::Choose(SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly3x3))
    );
    assert_eq!(
        row(&preview_choice, "Bilateral 5×5").intent,
        RowIntent::Choose(SettingChange::DenoisePreviewMode(DenoiseModeSetting::Bilateral5x5))
    );

    // Подстраница выбора снимка: все 5 вариантов + примечание «Applies from the next shot.».
    let photo_choice = simple(SettingsPage::Choice(SettingItem::DenoisePhotoMode), &settings);
    assert_eq!(
        rows(&photo_choice).iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
        ["Off", "Chroma 3×3", "Bilateral 3×3", "Chroma 5×5", "Bilateral 5×5"]
    );
    assert_eq!(
        row(&photo_choice, "Bilateral 3×3").intent,
        RowIntent::Choose(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral3x3))
    );
    assert!(
        photo_choice.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|text| text.contains("Applies from the next shot.")),
        "фото-режим вступает в силу со следующего снимка"
    );
}

#[test]
fn photo_group_shows_dng_mode_and_its_choice_page_works() {
    use settings_contract::{ApplyMoment, DngModeSetting};

    assert!(SettingsPage::Choice(SettingItem::DngMode).exists());
    assert_eq!(SettingItem::DngMode.apply_moment(), ApplyMoment::NextShot);

    let mut settings = AppSettings::default();
    let main_default = simple(SettingsPage::Main, &settings);
    assert_eq!(row(&main_default, "DNG").value.as_deref(), Some("Untouched"));

    settings.photo.dng_mode = DngModeSetting::Cleaned;
    let main_cleaned = simple(SettingsPage::Main, &settings);
    assert_eq!(row(&main_cleaned, "DNG").value.as_deref(), Some("Cleaned"));

    let choice_page = simple(SettingsPage::Choice(SettingItem::DngMode), &settings);
    assert_eq!(
        rows(&choice_page).iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
        ["Untouched", "Cleaned"]
    );
    assert_eq!(checked_labels(&choice_page), ["Cleaned"]);
    assert_eq!(
        row(&choice_page, "Untouched").intent,
        RowIntent::Choose(SettingChange::DngMode(DngModeSetting::Untouched))
    );
    assert_eq!(
        row(&choice_page, "Cleaned").intent,
        RowIntent::Choose(SettingChange::DngMode(DngModeSetting::Cleaned))
    );
}
