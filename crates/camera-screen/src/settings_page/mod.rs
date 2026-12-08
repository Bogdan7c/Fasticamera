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
mod labels;
mod pages;
mod text;

#[cfg(test)]
#[path = "content_tests.rs"]
mod content_tests;
#[cfg(test)]
mod denoise_tests;

pub use config::{HeifQualityRow, RecorderRows, SettingsPageConfig, SettingsPageConfigError};
pub use content::{GroupContent, PageContent, RowContent, RowIntent, ToggleTarget};
pub use pages::PageInputs;
pub use text::{FootnoteTexts, GroupCaptions, ItemLabels, NoticeText, NoticeTexts, SettingsPageText, ValueTexts};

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
        SettingItem::JpegQuality => &items.jpeg_quality,
        SettingItem::LensShading => &items.lens_shading,
        SettingItem::Metering => &items.metering,
        SettingItem::MediaFolder => &items.media_folder,
        SettingItem::SeriesLength => &items.series_length,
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
        // Страницы видео-настроек и видео-тумблеров Preserve добавятся в сессии video 11.
        SettingItem::PreserveVideoFormat
        | SettingItem::PreserveVideoColor
        | SettingItem::PreserveVideoStabilization
        | SettingItem::PreserveVideoAudio
        | SettingItem::VideoResolution
        | SettingItem::VideoFps
        | SettingItem::VideoCodec
        | SettingItem::VideoColorProfile
        | SettingItem::VideoViewAssist
        | SettingItem::VideoBitratePreset
        | SettingItem::VideoStabilizationMode
        | SettingItem::VideoStabilizationSensitivity
        | SettingItem::VideoStabilizationPanResponse
        | SettingItem::VideoAudioPipeline
        | SettingItem::VideoAudioFormat
        | SettingItem::VideoAudioSource
        | SettingItem::VideoAudioGainDb
        | SettingItem::VideoAudioLimiter
        | SettingItem::VideoAudioWindHpf
        | SettingItem::VideoAudioChannels
        | SettingItem::VideoStorageDestination
        | SettingItem::VideoMp4Muxer
        | SettingItem::VideoLowSpaceWarning
        | SettingItem::VideoDualCamEnabled
        | SettingItem::VideoDualCamPipAspect
        | SettingItem::VideoDualCamPip
        | SettingItem::VideoSlowMoBehavior
        | SettingItem::VideoLockCamera
        | SettingItem::VideoAutoLowLightFps
        | SettingItem::VideoTorch
        | SettingItem::VideoRecordSound => "",
    }
}

/// Заголовок страницы.
fn page_title(text: &SettingsPageText, page: SettingsPage) -> &str {
    match page {
        SettingsPage::Main => &text.settings_title,
        SettingsPage::Denoise => &text.denoise_title,
        SettingsPage::Advanced => &text.advanced_title,
        SettingsPage::Choice(item) => item_title(text, item),
    }
}

/// Собирает содержимое страницы `page`; `parent` — страница, на которую ведёт «назад» (`None` — к камере).
pub fn build_page(page: SettingsPage, parent: Option<SettingsPage>, inputs: &PageInputs<'_>) -> PageContent {
    let text = &inputs.config.text;
    let groups = match page {
        SettingsPage::Main => pages::main_groups(inputs),
        SettingsPage::Denoise => pages::denoise_groups(inputs),
        SettingsPage::Advanced => pages::advanced_groups(inputs),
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
        config,
    };
    Some(build_page(page, route.parent(), &inputs))
}
