//! Страница настроек как данные (16, решения 354–357): тексты и списки вариантов в конфиге, модель страницы —
//! чистая функция от снимка настроек.
//!
//! # Границы
//! * [`SettingsPageConfig`] — все тексты и списки (английские умолчания): в коде строк интерфейса нет.
//! * [`build_page`] — «что на странице»: группы, строки, значения, галочки, пояснения и намерения строк.
//!   Без сцены и рисования, поэтому проверяется обычными тестами.
//! * Виджет `widget::settings_page` раскладывает [`PageContent`] через `ui_kit::list` и ведёт прокрутку.

mod choices;
mod config;
mod content;
mod debug;
mod debug_scene_sharing;
mod debug_text;
mod labels;
mod metering_rate;
mod notice;
mod pages;
mod slider;
mod text;
mod video_choices;
mod video_explain;
mod video_labels;
mod video_pages;
mod video_text;

#[cfg(test)]
#[path = "content_tests.rs"]
mod content_tests;
#[cfg(test)]
mod debug_pause_preview_tests;
#[cfg(test)]
mod debug_raw_scene_tests;
#[cfg(test)]
mod debug_scene_sharing_tests;
#[cfg(test)]
mod debug_tests;
#[cfg(test)]
mod denoise_tests;
#[cfg(test)]
mod metering_rate_tests;
#[cfg(test)]
mod video_flow_tests;
#[cfg(test)]
mod video_honest_tests;
#[cfg(test)]
mod video_motion_cap_tests;
#[cfg(test)]
mod video_stabilization_availability_tests;
#[cfg(test)]
mod video_tests;

pub use config::{HeifQualityRow, SettingsPageConfig, SettingsPageConfigError};
pub use content::{GroupContent, PageContent, RowContent, RowIntent, SafPickerTarget, ToggleTarget};
pub use debug_text::DebugSettingsText;
pub use notice::{NumericNotice, NumericNoticeKind, SafNotice};
pub use pages::PageInputs;
pub(crate) use slider::clamp_edge;
pub use slider::{ClampEdge, KeyboardEntry, SliderTarget, SliderValue};
pub use text::{FootnoteTexts, GroupCaptions, ItemLabels, NoticeText, NoticeTexts, SettingsPageText, ValueTexts};
pub use video_text::{VideoFootnoteTexts, VideoGroupCaptions, VideoItemLabels, VideoSettingsText, VideoValueTexts};

use settings_contract::SettingItem;

use crate::settings_view::SettingsPage;

/// Название пункта для шапки подстраницы.
fn item_title(text: &SettingsPageText, item: SettingItem) -> &str {
    let items = &text.items;
    match item {
        SettingItem::PhotoFormat => &items.photo_format,
        SettingItem::DngMode => &items.dng_mode,
        SettingItem::HeifQuality => &items.heif_quality,
        SettingItem::MirrorFront => &items.mirror_front,
        SettingItem::Flicker => &items.flicker,
        SettingItem::EvStep => &items.ev_step,
        SettingItem::EvRange => &items.ev_range,
        SettingItem::LowLightPriority => &items.low_light_priority,
        SettingItem::LowLightIsoThreshold => &items.low_light_iso_threshold,
        SettingItem::LowLightMaxShutter => &items.low_light_max_shutter,
        SettingItem::WhiteOnReturn => &items.white_on_return,
        SettingItem::WhiteFollowSpeed => &items.white_follow_speed,
        SettingItem::WhiteButtonSide => &items.white_button_side,
        SettingItem::StartupPreset => &items.startup_preset,
        SettingItem::TimerSlots => &items.timer_slots,
        SettingItem::PreserveAspect => &items.preserve_aspect,
        SettingItem::PreserveRaw => &items.preserve_raw,
        SettingItem::PreserveExposure => &items.preserve_exposure,
        SettingItem::Haptics => &items.haptics,
        SettingItem::FlightRecorder => &text.debug.flight_recorder,
        SettingItem::DebugRawScene => &text.debug.raw_scene,
        SettingItem::DebugReferenceFrames => &text.debug.reference_frames,
        SettingItem::DebugPausePreview => &text.debug.pause_preview,
        SettingItem::DebugAllLayers => &text.debug.all_layers,
        SettingItem::DebugSummaryGrid => &text.debug.summary_grid,
        SettingItem::JpegQuality => &items.jpeg_quality,
        SettingItem::LensShading => &items.lens_shading,
        SettingItem::Metering => &items.metering,
        SettingItem::MeteringPeriod => &items.metering_period,
        SettingItem::MediaFolder => &items.media_folder,
        SettingItem::DenoisePolicy => &items.denoise_policy,
        SettingItem::DenoiseAutoPreset => &items.denoise_auto_preset,
        SettingItem::DenoisePreviewMode => &items.denoise_preview_mode,
        SettingItem::DenoisePhotoMode => &items.denoise_photo_mode,
        SettingItem::DenoiseStrength => &items.denoise_strength,
        SettingItem::DenoiseHotPixels => &items.denoise_hot_pixels,
        SettingItem::DenoiseTemporal => &items.denoise_temporal,
        SettingItem::DenoiseImageAlignment => &items.denoise_image_alignment,
        SettingItem::DenoiseSpatial => &items.denoise_spatial,
        // Сетка и уровень живут в шторке, своих страниц у них нет.
        SettingItem::Grid | SettingItem::Level => "",
        // Тумблеры слоёв журнала подстраницы не имеют.
        SettingItem::DebugLayer => "",
        // Тумблер «Full Warp Grid» подстраницы не имеет.
        SettingItem::DebugWarpGrid => "",
        SettingItem::VideoResolution => &text.video.items.resolution,
        SettingItem::VideoFps => &text.video.items.fps,
        SettingItem::VideoCodec => &text.video.items.codec,
        SettingItem::VideoColorProfile => &text.video.items.color,
        SettingItem::VideoViewAssist => &text.video.items.view_assist,
        SettingItem::VideoBitratePreset => &text.video.items.bitrate_preset,
        SettingItem::VideoStabilizationMode => &text.video.items.stabilization_mode,
        SettingItem::VideoStabilizationSensitivity => &text.video.items.stabilization_sensitivity,
        SettingItem::VideoStabilizationPanResponse => &text.video.items.stabilization_pan_response,
        SettingItem::VideoAudioPipeline => &text.video.items.audio_pipeline,
        SettingItem::VideoAudioFormat => &text.video.items.audio_format,
        SettingItem::VideoAudioSource => &text.video.items.audio_source,
        SettingItem::VideoAudioGainDb => &text.video.items.audio_gain_db,
        SettingItem::VideoAudioLimiter => &text.video.items.audio_limiter,
        SettingItem::VideoAudioWindHpf => &text.video.items.audio_wind_hpf,
        SettingItem::VideoAudioChannels => &text.video.items.audio_channels,
        SettingItem::VideoStorageDestination => &text.video.items.storage_destination,
        SettingItem::VideoMp4Muxer => &text.video.items.mp4_muxer,
        SettingItem::VideoLowSpaceWarning => &text.video.items.low_space_warning,
        SettingItem::VideoDualCamPipAspect => &text.video.items.dual_cam_pip_shape,
        SettingItem::VideoLockCamera => &text.video.items.lock_camera,
        SettingItem::VideoMotionShutterCap => &text.video.items.motion_shutter_cap,
        SettingItem::VideoAutoLowLightFps => &text.video.items.auto_low_light_fps,
        SettingItem::VideoRecordSound => &text.video.items.record_sound,
        SettingItem::PreserveVideoFormat => &text.video.items.preserve_format,
        SettingItem::PreserveVideoColor => &text.video.items.preserve_color,
        SettingItem::PreserveVideoStabilization => &text.video.items.preserve_stabilization,
        // Переключатели и пункты без собственной подстраницы вариантов.
        SettingItem::VideoDualCamEnabled
        | SettingItem::VideoDualCamPip
        | SettingItem::VideoSlowMoBehavior
        | SettingItem::VideoTorch => "",
    }
}

/// Заголовок страницы.
fn page_title(text: &SettingsPageText, page: SettingsPage) -> &str {
    match page {
        SettingsPage::Main => &text.settings_title,
        SettingsPage::Video => &text.video.page_title,
        SettingsPage::VideoHdrStandard => &text.video.hdr_standard_title,
        SettingsPage::VideoAudioQuality => &text.video.audio_quality_title,
        SettingsPage::VideoStorageDestination => &text.video.items.storage_destination,
        SettingsPage::Denoise => &text.denoise_title,
        SettingsPage::Advanced => &text.advanced_title,
        SettingsPage::Debug => &text.debug.page_title,
        SettingsPage::Choice(item) => item_title(text, item),
    }
}

/// Собирает содержимое страницы `page`; `parent` — страница, на которую ведёт «назад» (`None` — к камере).
pub fn build_page(page: SettingsPage, parent: Option<SettingsPage>, inputs: &PageInputs<'_>) -> PageContent {
    let text = &inputs.config.text;
    let groups = match page {
        SettingsPage::Main => pages::main_groups(inputs),
        SettingsPage::Video => video_pages::video_groups(inputs),
        SettingsPage::VideoHdrStandard => video_choices::hdr_standard_groups(inputs),
        SettingsPage::VideoAudioQuality => video_choices::audio_quality_groups(inputs),
        SettingsPage::VideoStorageDestination => video_choices::storage_destination_groups(inputs),
        SettingsPage::Denoise => pages::denoise_groups(inputs),
        SettingsPage::Advanced => pages::advanced_groups(inputs),
        SettingsPage::Debug => debug::debug_groups(inputs),
        SettingsPage::Choice(item) => choices::choice_groups(inputs, item),
    };
    let back_label = match parent {
        Some(parent) => page_title(text, parent).to_owned(),
        None => text.back_to_camera.clone(),
    };
    PageContent {
        page,
        title: page_title(text, page).to_owned(),
        back_label,
        groups,
    }
}

/// Содержимое открытой страницы по состоянию экрана; `None` — страница закрыта. Значения берутся из снимка настроек,
/// до первого снимка — умолчания словаря (на экране, где снимок не приходил, страница честно показывает умолчания).
pub fn current_page(state: &crate::state::ScreenState, config: &SettingsPageConfig) -> Option<PageContent> {
    let route = state.settings_view().route();
    let page = route.current()?;
    let snapshot = state.settings_view().snapshot();
    let defaults = settings_contract::AppSettings::default();
    let saved = settings_contract::PersistenceState::Saved;
    let inputs = PageInputs {
        settings: snapshot.map_or(&defaults, |snapshot| &snapshot.settings),
        persistence: snapshot.map_or(&saved, |snapshot| &snapshot.persistence),
        warnings: snapshot.map_or(&[], |snapshot| snapshot.warnings.as_slice()),
        presets: state.preset_entries(),
        video_facts: state.video().facts(),
        saf_notice: state.settings_view().saf_notice(),
        numeric_notice: state.settings_view().numeric_notice(),
        config,
    };
    let mut content = build_page(page, route.parent(), &inputs);
    // Подтверждение очистки журналов — состояние экрана, а не настройка: подпись строки меняется здесь.
    debug::show_clear_confirmation(&mut content, state.settings_view().clear_confirmation(), &config.text);
    // Раздача сцен по сети — тоже состояние экрана: группа тумблера заменяется живой.
    debug_scene_sharing::show_scene_sharing(&mut content, state.settings_view().scene_sharing(), &config.text);
    Some(content)
}
