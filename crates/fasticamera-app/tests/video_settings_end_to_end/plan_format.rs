//! Формат и кодек: правка на странице `Settings → Video ›` меняет то, с чем открывается кодер и взводится видеопуть.

use camera_screen::SettingsPage;
use camera_screen::settings_page::SliderTarget;
use settings_contract::{SettingChange, SettingItem, VideoQuickChoice};
use shell_contract::video_recorder::VideoCodecKind;
use ui_kit::list::SwitchState;
use video_contract::{
    BitratePreset, HdrStandard, ManualBitrateMbps, VideoCodec, VideoColorMode, VideoFps, VideoResolution,
    ViewAssistMode,
};

use super::expect::{Color, DEFAULT_TRACK, Track, assert_track};
use super::stand::Stand;

const CODEC_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoCodec);
const COLOR_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoColorProfile);
const BITRATE_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoBitratePreset);
const RESOLUTION_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoResolution);
const FPS_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoFps);

/// Ручной битрейт, который вводит тест: ниже безопасного потолка 4K60 HEVC (100 Мбит/с) и H.264 (80 Мбит/с).
const MANUAL_MBPS: u16 = 68;

/// Выбор строки «в режиме цвета `mode`» на странице умолчаний.
fn choose_color(stand: &mut Stand, mode: VideoColorMode) {
    stand.open_subpage(SettingsPage::Video, COLOR_PAGE);
    stand.choose(
        COLOR_PAGE,
        SettingChange::VideoDefault(VideoQuickChoice::ColorMode(mode)),
    );
    stand.back();
}

/// Выбор пресета битрейта через его подстраницу.
fn choose_bitrate(stand: &mut Stand, preset: BitratePreset) {
    stand.open_subpage(SettingsPage::Video, BITRATE_PAGE);
    stand.choose(BITRATE_PAGE, SettingChange::VideoBitratePreset(preset));
    stand.back();
}

#[test]
fn untouched_settings_record_4k60_hevc_sdr_with_the_standard_bitrate() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    let clip = stand.record_clip();
    assert_track(&clip, DEFAULT_TRACK);
}

#[test]
fn codec_choice_reaches_the_encoder_and_is_pinned_to_hevc_in_hdr_and_log_without_forgetting_it() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // H.264 в SDR: страница предлагает выбор, кодер получает H.264 (потолок 4K60 H.264 ниже: Standard не режется).
    let sdr = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, CODEC_PAGE);
        s.choose(CODEC_PAGE, SettingChange::VideoCodec(VideoCodec::H264));
    });
    assert_track(
        &sdr,
        Track {
            codec: VideoCodecKind::H264,
            ..DEFAULT_TRACK
        },
    );

    // HLG: строка кодека на странице больше не ведёт на выбор (прибита), а кодер получает HEVC 10-bit.
    let hlg = stand.change_settings_and_record(|s| {
        choose_color(s, VideoColorMode::Hdr);
        assert!(
            !s.page_opens(SettingsPage::Video, CODEC_PAGE),
            "в HDR строка кодека не должна вести на выбор H.264"
        );
    });
    assert_track(
        &hlg,
        Track {
            codec: VideoCodecKind::Hevc,
            color: Color::Hlg,
            bitrate_kbps: 60_000,
            ..DEFAULT_TRACK
        },
    );

    // LOG: то же самое.
    let log = stand.change_settings_and_record(|s| {
        choose_color(s, VideoColorMode::Log);
        assert!(!s.page_opens(SettingsPage::Video, CODEC_PAGE));
    });
    assert_track(
        &log,
        Track {
            codec: VideoCodecKind::Hevc,
            color: Color::Log,
            bitrate_kbps: 60_000,
            ..DEFAULT_TRACK
        },
    );

    // Назад в SDR: выбор H.264 не забыт, строка снова ведёт на выбор.
    let back_to_sdr = stand.change_settings_and_record(|s| {
        choose_color(s, VideoColorMode::Sdr);
        assert!(s.page_opens(SettingsPage::Video, CODEC_PAGE));
    });
    assert_track(
        &back_to_sdr,
        Track {
            codec: VideoCodecKind::H264,
            ..DEFAULT_TRACK
        },
    );
}

#[test]
fn hdr_standard_hlg_or_pq_reaches_encoder_and_render_path() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    let pq = stand.change_settings_and_record(|s| {
        choose_color(s, VideoColorMode::Hdr);
        s.open_subpage(SettingsPage::Video, SettingsPage::VideoHdrStandard);
        s.choose(
            SettingsPage::VideoHdrStandard,
            SettingChange::VideoHdrStandard(HdrStandard::Pq),
        );
    });
    assert_track(
        &pq,
        Track {
            color: Color::Pq,
            bitrate_kbps: 60_000,
            ..DEFAULT_TRACK
        },
    );

    let hlg = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, SettingsPage::VideoHdrStandard);
        s.choose(
            SettingsPage::VideoHdrStandard,
            SettingChange::VideoHdrStandard(HdrStandard::Hlg),
        );
    });
    assert_track(
        &hlg,
        Track {
            color: Color::Hlg,
            bitrate_kbps: 60_000,
            ..DEFAULT_TRACK
        },
    );
}

#[test]
fn log_view_assist_switches_the_preview_look_but_not_the_recorded_log_signal() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    let preview_looks = |stand: &Stand| {
        stand
            .platform
            .events()
            .into_iter()
            .filter(|event| event.starts_with("render:view_assist:"))
            .collect::<Vec<_>>()
    };
    let looks_before = preview_looks(&stand);

    let clip = stand.change_settings_and_record(|s| {
        choose_color(s, VideoColorMode::Log);
        s.set_toggle(
            SettingsPage::Video,
            camera_screen::settings_page::ToggleTarget::VideoViewAssist,
            SwitchState::On,
        );
    });
    assert_track(
        &clip,
        Track {
            color: Color::Log,
            bitrate_kbps: 60_000,
            ..DEFAULT_TRACK
        },
    );
    let looks_after = preview_looks(&stand);
    assert_eq!(
        looks_after.last().map(String::as_str),
        Some(format!("render:view_assist:{:?}", ViewAssistMode::Rec709Preview).as_str()),
        "рендер получил просмотр Rec.709 для LOG; было {looks_before:?}, стало {looks_after:?}"
    );
    // Просмотр — только подсказка на экране: в файл по-прежнему уходит плоский LOG ACEScct (проверил `assert_track`).
}

#[test]
fn bitrate_presets_reach_the_encoder_at_4k60_sdr_hevc() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // Таблицы плана для 4K60 SDR HEVC, кбит/с: Standard 50 000, High 75 000, YouTube 60 000;
    // Maximum = безопасный потолок устройства для этого режима (100 000); Social в 4K откатывается на Standard.
    let cases = [
        (BitratePreset::High, 75_000),
        (BitratePreset::YouTube, 60_000),
        (BitratePreset::Maximum, 100_000),
        (BitratePreset::Social, 50_000),
        (BitratePreset::Standard, 50_000),
    ];
    for (preset, expected_kbps) in cases {
        let clip = stand.change_settings_and_record(|s| choose_bitrate(s, preset));
        assert_track(
            &clip,
            Track {
                bitrate_kbps: expected_kbps,
                ..DEFAULT_TRACK
            },
        );
    }

    // Ручной битрейт вводится с клавиатуры в ползунок и доходит до кодера как есть.
    let manual = stand.change_settings_and_record(|s| {
        choose_bitrate(s, BitratePreset::ManualMbps(ManualBitrateMbps::default()));
        s.enter_number(SliderTarget::VideoManualBitrateMbps, &MANUAL_MBPS.to_string());
    });
    assert_track(
        &manual,
        Track {
            bitrate_kbps: u32::from(MANUAL_MBPS) * 1_000,
            ..DEFAULT_TRACK
        },
    );
}

#[test]
fn manual_bitrate_above_the_device_ceiling_is_cut_to_it_before_the_encoder() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    // H.264 в 4K60 SDR: безопасный потолок 80 Мбит/с; пользователь просит 150.
    let clip = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, CODEC_PAGE);
        s.choose(CODEC_PAGE, SettingChange::VideoCodec(VideoCodec::H264));
        s.back();
        choose_bitrate(s, BitratePreset::ManualMbps(ManualBitrateMbps::default()));
        s.enter_number(SliderTarget::VideoManualBitrateMbps, "150");
    });
    assert_track(
        &clip,
        Track {
            codec: VideoCodecKind::H264,
            bitrate_kbps: 80_000,
            ..DEFAULT_TRACK
        },
    );
}

#[test]
fn social_preset_is_effective_only_at_1080p_sdr_and_falls_back_in_hdr() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // 1080p30 SDR: Social = 12 Мбит/с.
    let social = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, RESOLUTION_PAGE);
        s.choose(
            RESOLUTION_PAGE,
            SettingChange::VideoDefault(VideoQuickChoice::Resolution(VideoResolution::P1080)),
        );
        s.back();
        s.open_subpage(SettingsPage::Video, FPS_PAGE);
        s.choose(
            FPS_PAGE,
            SettingChange::VideoDefault(VideoQuickChoice::Fps(VideoFps::Fps30)),
        );
        s.back();
        choose_bitrate(s, BitratePreset::Social);
    });
    assert_track(
        &social,
        Track {
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate_kbps: 12_000,
            ..DEFAULT_TRACK
        },
    );

    // Тот же пресет в HDR 1080p30: Social не действует, работает Standard для 10-бит (18 Мбит/с).
    let hdr = stand.change_settings_and_record(|s| choose_color(s, VideoColorMode::Hdr));
    assert_track(
        &hdr,
        Track {
            width: 1920,
            height: 1080,
            fps: 30,
            color: Color::Hlg,
            bitrate_kbps: 18_000,
            ..DEFAULT_TRACK
        },
    );
}

#[test]
fn resolution_and_fps_defaults_from_settings_reach_the_render_path_and_the_encoder() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    let clip = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, RESOLUTION_PAGE);
        s.choose(
            RESOLUTION_PAGE,
            SettingChange::VideoDefault(VideoQuickChoice::Resolution(VideoResolution::P1080)),
        );
        s.back();
        s.open_subpage(SettingsPage::Video, FPS_PAGE);
        s.choose(
            FPS_PAGE,
            SettingChange::VideoDefault(VideoQuickChoice::Fps(VideoFps::Fps24)),
        );
    });
    // 1080p24 SDR HEVC Standard: 14 Мбит/с по таблице.
    assert_track(
        &clip,
        Track {
            width: 1920,
            height: 1080,
            fps: 24,
            bitrate_kbps: 14_000,
            ..DEFAULT_TRACK
        },
    );
}
