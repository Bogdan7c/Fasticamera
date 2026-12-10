//! Честные подписи `Settings → Video ›`: умолчания против живого значения, срез битрейта потолком устройства,
//! откат «Соцсетей», поведение `Horizon`, уведомления ввода и статус носителя.

use settings_contract::{AppSettings, SettingChange, VideoQuickChoice};
use video_contract::{
    AudioPipelineMode, BitratePreset, HdrStandard, ManualBitrateMbps, StabilizationMode, StorageAvailability,
    StorageDestination, UriRef, VideoColorMode, VideoColorProfile, VideoFps, VideoResolution,
};

use super::content_tests::{checked_labels, row, rows, simple};
use super::{
    ClampEdge, NumericNotice, NumericNoticeKind, PageContent, PageInputs, RowIntent, SettingsPageConfig, SliderTarget,
    SliderValue, build_page,
};
use crate::settings_view::SettingsPage;
use crate::video::{CheckedStorage, VideoFacts};

fn page_with(
    page: SettingsPage,
    settings: &AppSettings,
    facts: &VideoFacts,
    numeric_notice: Option<NumericNotice>,
) -> PageContent {
    let config = SettingsPageConfig::default();
    build_page(
        page,
        Some(SettingsPage::Video),
        &PageInputs {
            settings,
            persistence: &settings_contract::PersistenceState::Saved,
            warnings: &[],
            presets: &[],
            video_facts: facts,
            saf_notice: None,
            numeric_notice,
            config: &config,
        },
    )
}

fn group_footnote<'a>(page: &'a PageContent, caption: &str) -> &'a str {
    page.groups
        .iter()
        .find(|group| group.caption.as_deref() == Some(caption))
        .and_then(|group| group.footnote.as_deref())
        .unwrap_or("")
}

fn manual(mbps: u16) -> BitratePreset {
    BitratePreset::ManualMbps(ManualBitrateMbps::try_from(mbps).expect("в диапазоне"))
}

#[test]
fn settings_rows_show_the_defaults_while_the_live_quick_choice_differs() {
    let mut settings = AppSettings::default();
    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
    settings.choose_video_default(VideoQuickChoice::Stabilization(StabilizationMode::Action));
    // Экран VIDEO переключил живые значения — страница настроек их не показывает.
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P720));
    settings.choose_video_live(VideoQuickChoice::Stabilization(StabilizationMode::Off));

    let page = simple(SettingsPage::Video, &settings);
    assert_eq!(row(&page, "Resolution").value.as_deref(), Some("1080p FHD"));
    assert_eq!(row(&page, "Stabilization").value.as_deref(), Some("Action"));
    assert!(
        rows(&page).iter().any(|r| r.label == "Sensitivity"),
        "видимость строк следует умолчанию (Action), а не живому Off"
    );

    let choices = simple(
        SettingsPage::Choice(settings_contract::SettingItem::VideoResolution),
        &settings,
    );
    assert_eq!(checked_labels(&choices), ["1080p FHD"]);
    assert_eq!(
        row(&choices, "4K UHD").intent,
        RowIntent::Choose(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
            VideoResolution::Uhd4K
        )))
    );
}

#[test]
fn color_page_picks_the_default_mode_and_the_hdr_standard_page_picks_the_preference() {
    let mut settings = AppSettings::default();
    settings.choose_hdr_standard(HdrStandard::Pq);
    settings.choose_video_default(VideoQuickChoice::ColorMode(VideoColorMode::Hdr));
    settings.choose_video_live(VideoQuickChoice::ColorMode(VideoColorMode::Sdr));

    let color = simple(
        SettingsPage::Choice(settings_contract::SettingItem::VideoColorProfile),
        &settings,
    );
    assert_eq!(checked_labels(&color), ["HDR (10-bit)"]);
    assert_eq!(
        row(&color, "LOG (ACEScct)").intent,
        RowIntent::Choose(SettingChange::VideoDefault(VideoQuickChoice::ColorMode(
            VideoColorMode::Log
        )))
    );
    assert_eq!(
        settings.video_defaults.color,
        VideoColorProfile::Hdr10Pq,
        "умолчание HDR — предпочтённого стандарта"
    );

    let main = simple(SettingsPage::Video, &settings);
    assert_eq!(row(&main, "HDR standard").value.as_deref(), Some("HDR10 (PQ)"));

    let standard = simple(SettingsPage::VideoHdrStandard, &settings);
    assert_eq!(checked_labels(&standard), ["HDR10 (PQ)"]);
    assert_eq!(
        row(&standard, "HLG 10-bit").intent,
        RowIntent::Choose(SettingChange::VideoHdrStandard(HdrStandard::Hlg))
    );
}

#[test]
fn manual_bitrate_above_the_device_limit_keeps_the_requested_pill_and_explains_the_applied_value() {
    let mut settings = AppSettings::default();
    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
    settings.choose_video_default(VideoQuickChoice::Fps(VideoFps::Fps24));
    settings.video.bitrate_preset = manual(220);

    let page = simple(SettingsPage::Video, &settings);
    assert_eq!(row(&page, "Manual bitrate").value.as_deref(), Some("220 Mbps"));
    let footnote = group_footnote(&page, "Format & Codec");
    assert!(
        footnote.contains("This format records at most 50 Mbps."),
        "1080p24 режется до безопасного потолка 50 Мбит/с: {footnote}"
    );

    settings.video.bitrate_preset = manual(40);
    let within = simple(SettingsPage::Video, &settings);
    assert!(!group_footnote(&within, "Format & Codec").contains("at most"));
}

#[test]
fn the_social_fallback_note_appears_only_where_social_does_not_apply() {
    let mut settings = AppSettings::default();
    settings.video.bitrate_preset = BitratePreset::Social;
    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
    settings.choose_video_default(VideoQuickChoice::ColorMode(VideoColorMode::Sdr));
    let on_1080p_sdr = simple(SettingsPage::Video, &settings);
    assert!(
        !group_footnote(&on_1080p_sdr, "Format & Codec").contains("Social applies"),
        "на 1080p SDR «Соцсети» работают — сноски нет"
    );

    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::Uhd4K));
    let on_4k = simple(SettingsPage::Video, &settings);
    assert!(group_footnote(&on_4k, "Format & Codec").contains("this format records with Standard"));
}

#[test]
fn horizon_is_named_after_what_it_really_does_at_the_default_resolution() {
    let mut settings = AppSettings::default();
    // `Horizon` в 4K доступен только до 30 к/с (решение 10.12.2026): умолчание — 4K30.
    settings.choose_video_default(VideoQuickChoice::Fps(VideoFps::Fps30));
    settings.choose_video_default(VideoQuickChoice::Stabilization(StabilizationMode::Horizon));
    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::Uhd4K));
    let at_4k = simple(SettingsPage::Video, &settings);
    assert_eq!(
        row(&at_4k, "Stabilization").value.as_deref(),
        Some("Horizon Leveling ±31°")
    );

    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
    let at_1080p = simple(SettingsPage::Video, &settings);
    assert_eq!(
        row(&at_1080p, "Stabilization").value.as_deref(),
        Some("Horizon Lock 360°")
    );

    let options = simple(
        SettingsPage::Choice(settings_contract::SettingItem::VideoStabilizationMode),
        &settings,
    );
    assert_eq!(checked_labels(&options), ["Horizon Lock 360°"]);
}

#[test]
fn a_numeric_notice_leads_the_footnote_of_its_own_slider_group_only() {
    let mut settings = AppSettings::default();
    settings.video.bitrate_preset = manual(220);
    settings.video.audio.pipeline = AudioPipelineMode::OwnDsp;
    let clamped = NumericNotice {
        target: SliderTarget::VideoManualBitrateMbps,
        kind: NumericNoticeKind::Clamped {
            edge: ClampEdge::Maximum,
            applied: SliderValue::ManualBitrate(ManualBitrateMbps::MAX),
        },
    };
    let page = page_with(SettingsPage::Video, &settings, &VideoFacts::default(), Some(clamped));
    assert!(group_footnote(&page, "Format & Codec").starts_with("Maximum 220 Mbps."));
    assert!(!group_footnote(&page, "Audio").contains("Maximum"));

    let gain_notice = NumericNotice {
        target: SliderTarget::VideoAudioGainDb,
        kind: NumericNoticeKind::NotANumber,
    };
    let audio = page_with(
        SettingsPage::Video,
        &settings,
        &VideoFacts::default(),
        Some(gain_notice),
    );
    assert_eq!(group_footnote(&audio, "Audio"), "Enter a whole number.");
}

#[test]
fn preserve_settings_have_no_audio_system_toggle() {
    let page = simple(SettingsPage::Video, &AppSettings::default());
    let preserve = page
        .groups
        .iter()
        .find(|group| group.caption.as_deref() == Some("Preserve Settings"))
        .expect("группа Preserve");
    let labels: Vec<&str> = preserve.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["Video format", "Color & LOG", "Stabilization"]);
}

#[test]
fn dual_cam_texts_promise_only_what_is_recorded() {
    let settings = AppSettings::default();
    let fps = simple(
        SettingsPage::Choice(settings_contract::SettingItem::VideoFps),
        &settings,
    );
    let fps_note = fps.groups[0].footnote.as_deref().unwrap_or("");
    assert!(fps_note.contains("Dual-Cam records 24 or 30 fps"), "{fps_note}");
    assert!(!fps_note.contains("1080p60"), "{fps_note}");

    let shapes = simple(
        SettingsPage::Choice(settings_contract::SettingItem::VideoDualCamPipAspect),
        &settings,
    );
    assert!(rows(&shapes).iter().any(|r| r.label == "Match Frame"));
    assert!(
        shapes.groups[0]
            .footnote
            .as_deref()
            .unwrap_or("")
            .contains("9:16 upright, 16:9 sideways")
    );
}

/// Факты проверки носителя для папки `label` по адресу `uri`.
fn folder_checked(uri: &StorageDestination, label: &str) -> VideoFacts {
    VideoFacts {
        storage: Some(CheckedStorage {
            destination: uri.clone(),
            availability: StorageAvailability::Ready {
                label: label.into(),
                is_removable_usb: false,
                free_bytes: 1,
                total_bytes: 2,
            },
        }),
        ..VideoFacts::default()
    }
}

#[test]
fn storage_summary_says_checking_until_facts_about_this_destination_arrive() {
    let folder_a = StorageDestination::CustomSafFolder(UriRef::try_from("content://f/a".to_owned()).unwrap());
    let folder_b = StorageDestination::CustomSafFolder(UriRef::try_from("content://f/b".to_owned()).unwrap());
    let mut settings = AppSettings::default();
    settings.video.storage = StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/tree".to_owned()).unwrap());
    let before_facts = simple(SettingsPage::Video, &settings);
    assert_eq!(
        row(&before_facts, "Save location").value.as_deref(),
        Some("USB · Checking…")
    );

    // Факты прежней папки A не подписывают новый USB-том.
    let facts_a = folder_checked(&folder_a, "Movies");
    let with_stale = page_with(SettingsPage::Video, &settings, &facts_a, None);
    assert_eq!(
        row(&with_stale, "Save location").value.as_deref(),
        Some("USB · Checking…")
    );

    // Папка A: её факты — её подпись.
    settings.video.storage = folder_a;
    let on_a = page_with(SettingsPage::Video, &settings, &facts_a, None);
    assert_eq!(row(&on_a, "Save location").value.as_deref(), Some("Folder · Movies"));

    // Смена A → B: пока служба не проверила B, подпись «Checking…», а не имя папки A.
    settings.video.storage = folder_b.clone();
    let switched = page_with(SettingsPage::Video, &settings, &facts_a, None);
    assert_eq!(
        row(&switched, "Save location").value.as_deref(),
        Some("Folder · Checking…")
    );

    // Пришли факты B — подпись B.
    let facts_b = folder_checked(&folder_b, "Clips");
    let checked_b = page_with(SettingsPage::Video, &settings, &facts_b, None);
    assert_eq!(
        row(&checked_b, "Save location").value.as_deref(),
        Some("Folder · Clips")
    );
}
