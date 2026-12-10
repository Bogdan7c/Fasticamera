//! Тесты модели и текстового атласа раздела `Settings → Video ›`.

use std::collections::BTreeSet;

use settings_contract::{AppSettings, SettingChange, SettingItem};
use shell_contract::saf_storage::{SafPickOutcome, SafPickRequestId, SafPickResult};
use shell_contract::text_input::{TextInputOutcome, TextInputResult, TextPurpose, TextRequestId};
use ui_kit::list::{RowAccessory, SliderState};
use video_contract::{
    AacBitrateKbps, AudioFormat, AudioGainDb, AudioPipelineMode, BitratePreset, ManualBitrateMbps, Mp4MuxerBackend,
    PcmBitDepth, StabilizationMode, StabilizationSensitivity, StorageAvailability, StorageDestination, UriRef,
    VideoCodec, VideoColorProfile, VideoResolution,
};

use super::content_tests::{checked_labels, row, rows, simple};
use super::{
    KeyboardEntry, PageContent, PageInputs, RowIntent, SafNotice, SafPickerTarget, SettingsPageConfig, SliderTarget,
    SliderValue, ToggleTarget, build_page,
};
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, Rejection};
use crate::settings_view::SettingsPage;
use crate::test_support::Screen;
use crate::video::{CheckedStorage, VideoFacts};

fn page_with_facts(
    page: SettingsPage,
    settings: &AppSettings,
    video_facts: &VideoFacts,
    saf_notice: Option<SafNotice>,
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
            config: &config,
            video_facts,
            saf_notice,
            numeric_notice: None,
        },
    )
}

fn collect_json_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_strings(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values() {
                collect_json_strings(item, out);
            }
        }
        _ => {}
    }
}

#[test]
fn all_default_video_settings_strings_only_use_baked_atlas_glyphs() {
    #[derive(serde::Deserialize)]
    struct BakeRange {
        from: u32,
        to: u32,
    }
    #[derive(serde::Deserialize)]
    struct BakeCharset {
        ranges: Vec<BakeRange>,
        extra: String,
    }
    #[derive(serde::Deserialize)]
    struct BakeFile {
        charset: BakeCharset,
    }

    let bake: BakeFile =
        serde_json::from_str(include_str!("../../../ui-draw/assets/bake.json")).expect("валидный bake.json");
    let mut allowed: BTreeSet<char> = bake.charset.extra.chars().collect();
    for range in bake.charset.ranges {
        for code in range.from..=range.to {
            if let Some(ch) = char::from_u32(code) {
                allowed.insert(ch);
            }
        }
    }

    let cfg = SettingsPageConfig::default();
    let json = serde_json::to_value(&cfg).expect("конфиг сериализуется");
    let mut strings = Vec::new();
    collect_json_strings(&json, &mut strings);

    for text in strings {
        for ch in text.chars() {
            assert!(
                allowed.contains(&ch),
                "символ {ch:?} (U+{:04X}) из строки {text:?} отсутствует в ui-draw/assets/bake.json",
                ch as u32
            );
        }
    }
}

#[test]
fn main_page_lists_video_entry_right_after_photo_and_opens_five_subgroups() {
    let settings = AppSettings::default();
    let main = simple(SettingsPage::Main, &settings);
    let video_row = row(&main, "Video");
    assert_eq!(video_row.intent, RowIntent::Open(SettingsPage::Video));

    let video_page = simple(SettingsPage::Video, &settings);
    let captions: Vec<_> = video_page.groups.iter().map(|g| g.caption.as_deref()).collect();
    assert_eq!(
        captions,
        [
            Some("Format & Codec"),
            Some("Stabilization & Camera"),
            Some("Audio"),
            Some("Dual-Cam & Storage"),
            Some("Preserve Settings"),
        ]
    );
    assert_eq!(video_page.back_label, "Settings");
    assert!(
        video_page.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|text| text.contains("Applies from the next recording.")),
        "у группы Format & Codec должна быть сноска NextRecording"
    );
}

#[test]
fn hdr_and_log_lock_codec_to_hevc_10bit_with_footnote_and_social_notes_1080p_sdr() {
    let mut settings = AppSettings::default();
    settings.video_defaults.color = VideoColorProfile::Hdr10Hlg;
    let hdr_page = simple(SettingsPage::Video, &settings);
    let codec_row = row(&hdr_page, "Codec");
    assert_eq!(codec_row.value.as_deref(), Some("HEVC 10-bit"));
    assert_eq!(codec_row.accessory, RowAccessory::None);
    assert_eq!(codec_row.intent, RowIntent::Inert);
    assert_eq!(
        row(&hdr_page, "HDR standard").intent,
        RowIntent::Open(SettingsPage::VideoHdrStandard)
    );
    assert!(
        hdr_page.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|t| t.contains("HEVC 10-bit")),
        "HDR должен объяснять блокировку кодека"
    );

    settings.video_defaults.color = VideoColorProfile::LogAcescct;
    let log_page = simple(SettingsPage::Video, &settings);
    assert_eq!(row(&log_page, "Codec").intent, RowIntent::Inert);
    assert_eq!(
        row(&log_page, "LOG View Assist").intent,
        RowIntent::Toggle(ToggleTarget::VideoViewAssist)
    );

    settings.video_defaults.color = VideoColorProfile::Sdr8Rec709;
    settings.video_defaults.resolution = VideoResolution::Uhd4K;
    settings.video.codec = VideoCodec::H264;
    settings.video.bitrate_preset = BitratePreset::Social;
    let social_page = simple(SettingsPage::Video, &settings);
    assert_eq!(
        row(&social_page, "Codec").intent,
        RowIntent::Open(SettingsPage::Choice(SettingItem::VideoCodec))
    );
    assert!(
        social_page.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|t| t.contains("1080p SDR")),
        "Social на 4K не действует: сноска об откате к Standard"
    );
}

#[test]
fn conditional_rows_for_manual_bitrate_stabilization_and_audio_pipeline_follow_snapshot() {
    let mut settings = AppSettings::default();
    settings.video.bitrate_preset = BitratePreset::ManualMbps(ManualBitrateMbps::try_from(85).unwrap());
    settings.video_defaults.stabilization = StabilizationMode::Off;
    settings.video.audio.pipeline = AudioPipelineMode::Vendor;
    settings.video.choose_audio_format(AudioFormat::WavLpcm {
        bits: PcmBitDepth::Bits24,
    });

    let page = simple(SettingsPage::Video, &settings);
    assert_eq!(row(&page, "Manual bitrate").value.as_deref(), Some("85 Mbps"));
    assert_eq!(
        row(&page, "Manual bitrate").intent,
        RowIntent::Slider {
            target: SliderTarget::VideoManualBitrateMbps,
            confirmed: SliderValue::ManualBitrate(ManualBitrateMbps::try_from(85).unwrap()),
        }
    );
    assert!(rows(&page).iter().all(|r| r.label != "Sensitivity"));
    assert!(rows(&page).iter().all(|r| r.label != "Pan response"));
    assert!(rows(&page).iter().all(|r| r.label != "Input gain"));
    assert!(rows(&page).iter().all(|r| r.label != "MP4 muxer"));
    assert_eq!(row(&page, "WAV depth").value.as_deref(), Some("24-bit"));

    let quality_subpage = simple(SettingsPage::VideoAudioQuality, &settings);
    assert_eq!(checked_labels(&quality_subpage), ["24-bit"]);
    assert_eq!(
        row(&quality_subpage, "16-bit").intent,
        RowIntent::Choose(SettingChange::VideoWavBitDepth(PcmBitDepth::Bits16))
    );

    settings.video.choose_audio_format(AudioFormat::Aac {
        bitrate_kbps: AacBitrateKbps::Kbps256,
    });
    settings.video.mp4_muxer = Mp4MuxerBackend::RustIsomMuxer;
    settings.video.audio.pipeline = AudioPipelineMode::OwnDsp;
    settings.video_defaults.stabilization = StabilizationMode::Horizon;
    let active_page = simple(SettingsPage::Video, &settings);
    assert_eq!(
        row(&active_page, "MP4 muxer").value.as_deref(),
        Some("Own Rust ISOBMFF")
    );
    assert!(matches!(
        row(&active_page, "Sensitivity").intent,
        RowIntent::Slider {
            target: SliderTarget::VideoStabilizationSensitivity,
            ..
        }
    ));
    assert!(matches!(
        row(&active_page, "Input gain").intent,
        RowIntent::Slider {
            target: SliderTarget::VideoAudioGainDb,
            ..
        }
    ));
}

#[test]
fn storage_destination_row_and_subpage_reflect_usb_connection_and_saf_notice() {
    let mut settings = AppSettings::default();
    settings.video.storage = StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/tree".to_owned()).unwrap());

    let disconnected = VideoFacts {
        storage: Some(CheckedStorage {
            destination: settings.video.storage.clone(),
            availability: StorageAvailability::ExternalStorageUnavailable {
                reason: "USB unplugged".into(),
            },
        }),
        ..VideoFacts::default()
    };
    let page_off = page_with_facts(SettingsPage::Video, &settings, &disconnected, None);
    assert_eq!(
        row(&page_off, "Save location").value.as_deref(),
        Some("USB · Disconnected")
    );

    let connected = VideoFacts {
        storage: Some(CheckedStorage {
            destination: settings.video.storage.clone(),
            availability: StorageAvailability::Ready {
                label: "SanDisk 128G".into(),
                is_removable_usb: true,
                free_bytes: 50_000_000_000,
                total_bytes: 128_000_000_000,
            },
        }),
        ..VideoFacts::default()
    };
    let subpage = page_with_facts(
        SettingsPage::VideoStorageDestination,
        &settings,
        &connected,
        Some(SafNotice::UsbDriveNotRemovable),
    );
    assert_eq!(checked_labels(&subpage), ["Choose USB OTG..."]);
    assert_eq!(
        row(&subpage, "Choose Folder...").intent,
        RowIntent::RequestSafPicker(SafPickerTarget::CustomFolder)
    );
    assert_eq!(
        row(&subpage, "Choose USB OTG...").intent,
        RowIntent::RequestSafPicker(SafPickerTarget::UsbOtg)
    );
    assert!(
        subpage.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|t| t.starts_with("This folder isn't on a removable USB OTG drive.")),
        "при выборе не-USB через SAF должна показываться заметка"
    );
}

#[test]
fn keyboard_entry_clamps_to_the_range_edges_cancels_on_empty_and_flags_non_numbers() {
    let bitrate = |mbps: u16| SliderValue::ManualBitrate(ManualBitrateMbps::try_from(mbps).unwrap());
    let number = |entry: KeyboardEntry| match entry {
        KeyboardEntry::Number(clamped) => (clamped.value, clamped.was_clamped()),
        other => panic!("ожидали число, получили {other:?}"),
    };
    assert_eq!(
        number(SliderTarget::VideoManualBitrateMbps.keyboard_entry(" 120 ")),
        (bitrate(120), false)
    );
    assert_eq!(
        number(SliderTarget::VideoManualBitrateMbps.keyboard_entry("999")),
        (bitrate(220), true)
    );
    assert_eq!(
        number(SliderTarget::VideoManualBitrateMbps.keyboard_entry("0")),
        (bitrate(1), true)
    );
    assert_eq!(
        number(SliderTarget::VideoManualBitrateMbps.keyboard_entry("99999999999999999999999")),
        (bitrate(220), true),
        "переполнение — это огромное число, а не «не число»"
    );
    assert_eq!(
        number(SliderTarget::VideoStabilizationSensitivity.keyboard_entry("101")),
        (
            SliderValue::Sensitivity(StabilizationSensitivity::try_from(100).unwrap()),
            true
        )
    );
    assert_eq!(
        number(SliderTarget::VideoAudioGainDb.keyboard_entry("+6")),
        (SliderValue::AudioGain(AudioGainDb::try_from(6).unwrap()), false)
    );
    assert_eq!(
        number(SliderTarget::VideoAudioGainDb.keyboard_entry("-30")),
        (SliderValue::AudioGain(AudioGainDb::try_from(-24).unwrap()), true)
    );
    assert_eq!(
        SliderTarget::VideoAudioGainDb.keyboard_entry("   "),
        KeyboardEntry::Empty
    );
    assert_eq!(
        SliderTarget::VideoAudioGainDb.keyboard_entry("6.5"),
        KeyboardEntry::NotANumber
    );
    assert_eq!(
        SliderTarget::VideoAudioGainDb.keyboard_entry("-"),
        KeyboardEntry::NotANumber
    );
    assert_eq!(
        SliderTarget::VideoManualBitrateMbps.keyboard_entry("abc"),
        KeyboardEntry::NotANumber
    );
}

#[test]
fn keyboard_limits_fit_the_widest_range_edge_including_the_sign() {
    assert_eq!(SliderTarget::VideoManualBitrateMbps.max_chars(), 3, "«220»");
    assert_eq!(SliderTarget::VideoStabilizationSensitivity.max_chars(), 3, "«100»");
    assert_eq!(SliderTarget::VideoAudioGainDb.max_chars(), 3, "«-24» и «+24»");
    for target in [
        SliderTarget::VideoManualBitrateMbps,
        SliderTarget::VideoStabilizationSensitivity,
        SliderTarget::VideoAudioGainDb,
    ] {
        assert_eq!(SliderTarget::for_text_purpose(target.text_purpose()), Some(target));
    }
    assert_eq!(SliderTarget::for_text_purpose(TextPurpose::NewPresetName), None);
}

#[test]
fn slider_drag_values_snap_to_the_step_and_the_value_text_matches_the_knob() {
    let config = SettingsPageConfig::default();
    let values = &config.text.video.values;
    let at = |target: SliderTarget, fraction: f32| target.value_at_fraction(fraction);
    assert_eq!(
        at(SliderTarget::VideoManualBitrateMbps, 0.0).value_text(values),
        "1 Mbps"
    );
    assert_eq!(
        at(SliderTarget::VideoManualBitrateMbps, 1.0).value_text(values),
        "220 Mbps"
    );
    assert_eq!(
        at(SliderTarget::VideoManualBitrateMbps, 0.5).value_text(values),
        "110 Mbps"
    );
    assert_eq!(
        at(SliderTarget::VideoStabilizationSensitivity, 0.33).value_text(values),
        "35%"
    );
    assert_eq!(at(SliderTarget::VideoAudioGainDb, 0.75).value_text(values), "+12 dB");
    assert_eq!(at(SliderTarget::VideoAudioGainDb, 0.25).value_text(values), "-12 dB");
    let ninety = SliderValue::Sensitivity(StabilizationSensitivity::try_from(90).unwrap());
    assert!((ninety.fraction() - 0.9).abs() < 1e-6);
    assert_eq!(
        at(SliderTarget::VideoStabilizationSensitivity, f32::NAN),
        at(SliderTarget::VideoStabilizationSensitivity, 0.0)
    );

    // Новое значение ручного битрейта не меняет вёрстку: перетаскивание не рвётся перестройкой.
    let mut s1 = AppSettings::default();
    s1.video.bitrate_preset = BitratePreset::ManualMbps(ManualBitrateMbps::try_from(50).unwrap());
    let mut s2 = s1.clone();
    s2.video.bitrate_preset = BitratePreset::ManualMbps(ManualBitrateMbps::try_from(100).unwrap());
    assert!(simple(SettingsPage::Video, &s1).same_layout_as(&simple(SettingsPage::Video, &s2)));
    assert_ne!(
        RowAccessory::Slider(SliderState::from_fraction(0.2)),
        RowAccessory::Slider(SliderState::from_fraction(0.5))
    );
}

#[test]
fn screen_handles_numeric_slider_keyboard_saf_picker_and_preserve_restore() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(crate::tools::ToolId::Settings));
    assert!(screen.state.is_settings_page_open());

    // Numeric input dialog for Audio Gain: request -> id -> commit -6 dB.
    let tap = screen.step(ScreenAction::SettingsSliderKeyboardRequested(
        SliderTarget::VideoAudioGainDb,
    ));
    let Some(Effect::RequestText { purpose, .. }) = tap.effects.first() else {
        panic!("ожидали Effect::RequestText, получили {:?}", tap.effects);
    };
    assert_eq!(*purpose, TextPurpose::VideoAudioGainDb);

    let id = TextRequestId(42);
    screen.step(ScreenAction::TextRequestIssued { id });
    let committed = screen.step(ScreenAction::TextInputFinished(TextInputResult {
        id,
        outcome: TextInputOutcome::Entered("-6".into()),
    }));
    assert!(
        committed
            .effects
            .contains(&Effect::Settings(SettingChange::VideoAudioGainDb(
                AudioGainDb::try_from(-6).unwrap()
            )))
    );

    // SAF USB OTG picker: non-USB folder shows notice without changing StorageDestination.
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Video));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::VideoStorageDestination));
    let saf_req = screen.step(ScreenAction::SafPickerRequested(SafPickerTarget::UsbOtg));
    assert!(saf_req.effects.contains(&Effect::RequestSafDirectory {
        target: SafPickerTarget::UsbOtg,
        initial_tree_uri: None,
    }));
    let saf_id = SafPickRequestId(7);
    screen.step(ScreenAction::SafDirectoryRequestIssued {
        id: saf_id,
        target: SafPickerTarget::UsbOtg,
    });
    let non_usb = screen.step(ScreenAction::SafDirectoryPicked(SafPickResult {
        id: saf_id,
        outcome: SafPickOutcome::Selected {
            tree_uri: "content://primary/Movies".into(),
            label: "Movies".into(),
            is_removable_usb: false,
        },
    }));
    assert!(
        non_usb
            .effects
            .iter()
            .all(|e| !matches!(e, Effect::Settings(SettingChange::VideoStorageDestination(_))))
    );
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        Some(SafNotice::UsbDriveNotRemovable)
    );

    // Valid USB OTG drive updates StorageDestination and clears notice.
    let saf_req2 = screen.step(ScreenAction::SafPickerRequested(SafPickerTarget::UsbOtg));
    assert!(saf_req2.effects.contains(&Effect::RequestSafDirectory {
        target: SafPickerTarget::UsbOtg,
        initial_tree_uri: None,
    }));
    let saf_id2 = SafPickRequestId(8);
    screen.step(ScreenAction::SafDirectoryRequestIssued {
        id: saf_id2,
        target: SafPickerTarget::UsbOtg,
    });
    let usb_ok = screen.step(ScreenAction::SafDirectoryPicked(SafPickResult {
        id: saf_id2,
        outcome: SafPickOutcome::Selected {
            tree_uri: "content://usb/tree/1".into(),
            label: "USB".into(),
            is_removable_usb: true,
        },
    }));
    assert!(
        usb_ok
            .effects
            .contains(&Effect::Settings(SettingChange::VideoStorageDestination(
                StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/tree/1".to_owned()).unwrap())
            )))
    );
    assert_eq!(screen.state.settings_view().saf_notice(), None);

    // Close settings back to root.
    for _ in 0..3 {
        screen.step(ScreenAction::SettingsBackRequested);
    }
    assert!(!screen.state.is_settings_page_open());

    // Rejected when settings closed.
    let closed = screen.step(ScreenAction::SafPickerRequested(SafPickerTarget::CustomFolder));
    assert_eq!(closed.outcome, ActionOutcome::Rejected(Rejection::SettingsPageClosed));
}
