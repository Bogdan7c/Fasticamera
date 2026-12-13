//! Тексты страницы настроек — **данные конфига экрана**, а не строки в коде (решение 356).
//!
//! Язык интерфейса — английский, как у всей камеры; перевод позже — правка этих данных. Умолчания ниже — английские
//! тексты `[spec]` решений 355–356; пояснения подстраниц `[estimate]` (формулировки подгоняются на приёмке).

use serde::{Deserialize, Serialize};

use super::config::SettingsPageConfigError;
use super::debug_text::DebugSettingsText;
use super::video_text::VideoSettingsText;

/// Все тексты страницы настроек.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SettingsPageText {
    /// Подпись «назад» на главной странице (ведёт к камере).
    pub back_to_camera: String,
    /// Заголовок главной страницы и подпись «назад» на подстраницах.
    pub settings_title: String,
    /// Строка «Denoise ›» и заголовок подраздела шумодава.
    pub denoise_title: String,
    /// Строка «Advanced ›» и заголовок страницы дополнительных настроек.
    pub advanced_title: String,
    /// Подписи групп.
    pub groups: GroupCaptions,
    /// Названия пунктов (строка страницы и заголовок подстраницы).
    pub items: ItemLabels,
    /// Названия вариантов.
    pub values: ValueTexts,
    /// Пояснения под группами и подстраницами.
    pub footnotes: FootnoteTexts,
    /// Предупреждения владельца настроек.
    pub notices: NoticeTexts,
    /// Тексты раздела `Settings → Video ›`.
    pub video: VideoSettingsText,
    /// Тексты раздела `Debug` (журнал «чёрного ящика»).
    pub debug: DebugSettingsText,
}

/// Место числа кадров в тексте `metering_every_n_frames`.
pub const METERING_COUNT_PLACEHOLDER: &str = "{n}";

impl ValueTexts {
    /// Текст «Every {n} frames» без места для числа показывал бы одно и то же при любой частоте: такой конфиг
    /// отвергается при сборке экрана.
    pub(super) fn validate_metering_template(&self) -> Result<(), SettingsPageConfigError> {
        if self.metering_every_n_frames.contains(METERING_COUNT_PLACEHOLDER) {
            Ok(())
        } else {
            Err(SettingsPageConfigError::MeteringTemplateWithoutPlaceholder)
        }
    }
}

/// Подписи групп (рисуются ЗАГЛАВНЫМИ самим списком).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GroupCaptions {
    pub notice: String,
    pub photo: String,
    pub exposure: String,
    pub white: String,
    pub look: String,
    pub timer: String,
    pub preserve: String,
    pub feedback: String,
    pub denoise: String,
    pub denoise_layers: String,
    pub recorder: String,
    pub advanced_image: String,
    pub advanced_metering: String,
    pub advanced_storage: String,
    pub timer_short: String,
    pub timer_medium: String,
    pub timer_long: String,
    pub preset_builtin: String,
    pub preset_user: String,
}

/// Названия пунктов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ItemLabels {
    pub photo_format: String,
    pub dng_mode: String,
    pub heif_quality: String,
    pub mirror_front: String,
    pub flicker: String,
    pub ev_step: String,
    pub ev_range: String,
    pub low_light_priority: String,
    pub low_light_iso_threshold: String,
    pub low_light_max_shutter: String,
    pub white_on_return: String,
    pub white_follow_speed: String,
    pub white_button_side: String,
    pub startup_preset: String,
    pub timer_slots: String,
    pub preserve_aspect: String,
    pub preserve_raw: String,
    pub preserve_exposure: String,
    pub haptics: String,
    pub jpeg_quality: String,
    pub lens_shading: String,
    pub metering: String,
    /// Строка «частота замера автоматики» (FR39) на странице «Advanced» и заголовок её подстраницы.
    pub metering_period: String,
    pub media_folder: String,
    pub series_length: String,
    pub denoise_policy: String,
    pub denoise_auto_preset: String,
    pub denoise_preview_mode: String,
    pub denoise_photo_mode: String,
    pub denoise_strength: String,
    pub denoise_hot_pixels: String,
    pub denoise_temporal: String,
    pub denoise_image_alignment: String,
    pub denoise_spatial: String,
}

/// Названия вариантов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ValueTexts {
    pub format_heif: String,
    pub format_jpeg: String,
    pub dng_untouched: String,
    pub dng_cleaned: String,
    pub flicker_off: String,
    pub flicker_50: String,
    pub flicker_60: String,
    pub ev_step_third: String,
    pub ev_step_half: String,
    pub ev_step_whole: String,
    pub ev_range_two: String,
    pub ev_range_three: String,
    pub low_light_keep_fps: String,
    pub low_light_longer_shutter: String,
    pub low_light_iso_200: String,
    pub low_light_iso_400: String,
    pub low_light_iso_800: String,
    pub low_light_iso_1600: String,
    pub low_light_shutter_30: String,
    pub low_light_shutter_20: String,
    pub low_light_shutter_15: String,
    pub low_light_shutter_10: String,
    pub low_light_shutter_5: String,
    pub on_return_take: String,
    pub on_return_keep: String,
    pub follow_100: String,
    pub follow_300: String,
    pub follow_600: String,
    pub follow_1000: String,
    pub side_right: String,
    pub side_left: String,
    pub preset_last_used: String,
    pub preset_honest: String,
    pub preset_as_eye: String,
    pub preset_missing: String,
    pub shading_off: String,
    pub shading_quarter: String,
    pub shading_half: String,
    pub shading_three_quarters: String,
    pub shading_full: String,
    pub metering_ours: String,
    pub metering_phone: String,
    /// Значение частоты замера при N = 1.
    pub metering_every_frame: String,
    /// Значение частоты замера при N > 1; обязано содержать [`METERING_COUNT_PLACEHOLDER`], на его место встаёт N.
    pub metering_every_n_frames: String,
    pub series_1: String,
    pub series_3: String,
    pub series_5: String,
    pub denoise_policy_auto: String,
    pub denoise_policy_manual: String,
    pub denoise_preset_balanced: String,
    pub denoise_preset_quality: String,
    pub denoise_preset_eco: String,
    pub denoise_off: String,
    pub denoise_chroma_3x3: String,
    pub denoise_bilateral_3x3: String,
    pub denoise_chroma_5x5: String,
    pub denoise_bilateral_5x5: String,
    pub denoise_strength_light: String,
    pub denoise_strength_standard: String,
    pub denoise_strength_strong: String,
    /// Единица секунд в сводке слотов («3 · 5 · 10 s»).
    pub seconds_unit: String,
    /// Разделитель в сводке слотов.
    pub slots_separator: String,
}

/// Пояснения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FootnoteTexts {
    /// «Со следующего снимка».
    pub next_shot: String,
    /// «Со следующей записи».
    pub next_recording: String,
    /// «При следующем запуске».
    pub next_launch: String,
    /// Под группой «Сохранять настройки».
    pub preserve: String,
    pub photo_format: String,
    pub dng_mode: String,
    pub heif_quality: String,
    pub flicker: String,
    pub ev_step: String,
    pub ev_range: String,
    pub low_light_priority: String,
    pub low_light_iso_threshold: String,
    pub low_light_max_shutter: String,
    pub white_on_return: String,
    pub white_follow_speed: String,
    pub white_button_side: String,
    pub startup_preset: String,
    pub timer_slots: String,
    pub jpeg_quality: String,
    pub lens_shading: String,
    pub metering: String,
    /// Под подстраницей частоты замера: что это и чем отзывается быстрый замер.
    pub metering_period: String,
    pub media_folder: String,
    pub series_length: String,
    pub denoise_policy: String,
    pub denoise_auto_preset: String,
    pub denoise_preview_mode: String,
    pub denoise_photo_mode: String,
    pub denoise_strength: String,
}

/// Пара «заголовок + пояснение» предупреждения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoticeText {
    pub headline: String,
    pub detail: String,
}

impl NoticeText {
    fn of(headline: &str, detail: &str) -> Self {
        Self {
            headline: headline.to_owned(),
            detail: detail.to_owned(),
        }
    }
}

/// Тексты предупреждений: по одному на вид предупреждения и на состояние хранения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NoticeTexts {
    pub corrupt_file_set_aside: NoticeText,
    pub newer_schema_kept_untouched: NoticeText,
    pub save_failed: NoticeText,
    pub legacy_white_imported: NoticeText,
    pub saves_refused: NoticeText,
    pub in_memory_only: NoticeText,
}

fn owned(text: &str) -> String {
    text.to_owned()
}

impl Default for SettingsPageText {
    fn default() -> Self {
        Self {
            back_to_camera: owned("Camera"),
            settings_title: owned("Settings"),
            denoise_title: owned("Denoise"),
            advanced_title: owned("Advanced"),
            groups: GroupCaptions::default(),
            items: ItemLabels::default(),
            values: ValueTexts::default(),
            footnotes: FootnoteTexts::default(),
            notices: NoticeTexts::default(),
            video: VideoSettingsText::default(),
            debug: DebugSettingsText::default(),
        }
    }
}

impl Default for GroupCaptions {
    fn default() -> Self {
        Self {
            notice: owned("Notice"),
            photo: owned("Photo"),
            exposure: owned("Exposure"),
            white: owned("White balance"),
            look: owned("Look"),
            timer: owned("Timer"),
            preserve: owned("Preserve settings"),
            feedback: owned("Feedback"),
            denoise: owned("Denoise"),
            denoise_layers: owned("Layers"),
            recorder: owned("Recorder"),
            advanced_image: owned("Image"),
            advanced_metering: owned("Metering"),
            advanced_storage: owned("Storage"),
            timer_short: owned("Short"),
            timer_medium: owned("Medium"),
            timer_long: owned("Long"),
            preset_builtin: owned("Built-in"),
            preset_user: owned("My presets"),
        }
    }
}

impl Default for ItemLabels {
    fn default() -> Self {
        Self {
            photo_format: owned("Format"),
            dng_mode: owned("DNG"),
            heif_quality: owned("HEIF quality"),
            mirror_front: owned("Mirror front camera"),
            flicker: owned("Flicker protection"),
            ev_step: owned("EV step"),
            ev_range: owned("EV range"),
            low_light_priority: owned("Low-light FPS"),
            low_light_iso_threshold: owned("60 fps ISO limit"),
            low_light_max_shutter: owned("Max auto shutter"),
            white_on_return: owned("On return"),
            white_follow_speed: owned("Follow speed"),
            white_button_side: owned("White button side"),
            startup_preset: owned("Startup preset"),
            timer_slots: owned("Slots"),
            preserve_aspect: owned("Aspect"),
            preserve_raw: owned("RAW"),
            preserve_exposure: owned("Exposure"),
            haptics: owned("Haptics"),
            jpeg_quality: owned("JPEG quality"),
            lens_shading: owned("Lens shading"),
            metering: owned("Metering"),
            metering_period: owned("Metering rate"),
            media_folder: owned("Photo folder"),
            series_length: owned("Series length"),
            denoise_policy: owned("Policy"),
            denoise_auto_preset: owned("Auto preset"),
            denoise_preview_mode: owned("Preview & video"),
            denoise_photo_mode: owned("Photo"),
            denoise_strength: owned("Strength"),
            denoise_hot_pixels: owned("Hot pixels"),
            denoise_temporal: owned("Temporal CR5"),
            denoise_image_alignment: owned("Image alignment"),
            denoise_spatial: owned("Spatial"),
        }
    }
}

impl Default for ValueTexts {
    fn default() -> Self {
        Self {
            format_heif: owned("HEIF"),
            format_jpeg: owned("JPEG"),
            dng_untouched: owned("Untouched"),
            dng_cleaned: owned("Cleaned"),
            flicker_off: owned("Off"),
            flicker_50: owned("50 Hz"),
            flicker_60: owned("60 Hz"),
            ev_step_third: owned("1/3"),
            ev_step_half: owned("1/2"),
            ev_step_whole: owned("1"),
            ev_range_two: owned("±2"),
            ev_range_three: owned("±3"),
            low_light_keep_fps: owned("Keep 60 fps"),
            low_light_longer_shutter: owned("Longer shutter"),
            low_light_iso_200: owned("200"),
            low_light_iso_400: owned("400"),
            low_light_iso_800: owned("800"),
            low_light_iso_1600: owned("1600"),
            low_light_shutter_30: owned("1/30 s (30 fps)"),
            low_light_shutter_20: owned("1/20 s (20 fps)"),
            low_light_shutter_15: owned("1/15 s (15 fps)"),
            low_light_shutter_10: owned("1/10 s (10 fps)"),
            low_light_shutter_5: owned("1/5 s (5 fps)"),
            on_return_take: owned("Take from phone"),
            on_return_keep: owned("Keep last"),
            follow_100: owned("0.1 s"),
            follow_300: owned("0.3 s"),
            follow_600: owned("0.6 s"),
            follow_1000: owned("1 s"),
            side_right: owned("Right"),
            side_left: owned("Left"),
            preset_last_used: owned("Last used"),
            preset_honest: owned("Honest"),
            preset_as_eye: owned("As the eye"),
            preset_missing: owned("Unavailable"),
            shading_off: owned("Off"),
            shading_quarter: owned("25%"),
            shading_half: owned("50%"),
            shading_three_quarters: owned("75%"),
            shading_full: owned("100%"),
            metering_ours: owned("Ours"),
            metering_phone: owned("Phone"),
            metering_every_frame: owned("Every frame"),
            metering_every_n_frames: owned("Every {n} frames"),
            series_1: owned("1 s"),
            series_3: owned("3 s"),
            series_5: owned("5 s"),
            denoise_policy_auto: owned("Auto"),
            denoise_policy_manual: owned("Manual"),
            denoise_preset_balanced: owned("Balanced"),
            denoise_preset_quality: owned("Quality"),
            denoise_preset_eco: owned("Eco"),
            denoise_off: owned("Off"),
            denoise_chroma_3x3: owned("Chroma 3×3"),
            denoise_bilateral_3x3: owned("Bilateral 3×3"),
            denoise_chroma_5x5: owned("Chroma 5×5"),
            denoise_bilateral_5x5: owned("Bilateral 5×5"),
            denoise_strength_light: owned("Light"),
            denoise_strength_standard: owned("Standard"),
            denoise_strength_strong: owned("Strong"),
            seconds_unit: owned("s"),
            slots_separator: owned(" · "),
        }
    }
}

impl Default for FootnoteTexts {
    fn default() -> Self {
        Self {
            next_shot: owned("Applies from the next shot."),
            next_recording: owned("Applies from the next recording."),
            next_launch: owned("Applies on next launch."),
            preserve: owned("Keeps your last choice when the camera restarts. Flash and timer always start off."),
            photo_format: owned("HEIF is smaller at the same quality. JPEG opens everywhere."),
            dng_mode: owned(
                "Untouched saves raw sensor data as captured. Cleaned saves the denoised mosaic with updated levels.",
            ),
            heif_quality: owned("Higher quality means bigger files."),
            flicker: owned(
                "Lamps on 50 or 60 Hz mains flicker. Protection keeps the exposure a multiple of the flicker period.",
            ),
            ev_step: owned("How far one notch of the exposure ruler moves."),
            ev_range: owned("How far the exposure ruler goes up and down, when the camera allows it."),
            low_light_priority: owned(
                "Keep 60 fps raises ISO up to the limit before lengthening the shutter. Longer shutter keeps lower ISO in dark scenes.",
            ),
            low_light_iso_threshold: owned("Highest ISO used at 60 fps before shutter speed slows down in low light."),
            low_light_max_shutter: owned(
                "Longest shutter auto exposure can use in low light. Longer values gather more light but lower preview frame rate and need a steadier hand.",
            ),
            white_on_return: owned("What the white balance does when you come back to the camera."),
            white_follow_speed: owned("How fast the white balance glides when it follows the phone."),
            white_button_side: owned("Which side of the shutter the white button sits on."),
            startup_preset: owned("Which look the camera starts with. Unsaved edits are dropped at launch."),
            timer_slots: owned("Three delays for the timer, always growing from short to long."),
            jpeg_quality: owned("Used when the format is JPEG."),
            lens_shading: owned("Evens out the dark corners of the lens."),
            metering: owned("Who measures the light: our own metering or the phone's."),
            metering_period: owned(
                "How often our auto exposure measures the scene. Every frame reacts fastest but costs the most power; at 60 fps every 15th frame is only 4 measurements a second, so exposure steps in jumps.",
            ),
            media_folder: owned("Where new photos are saved."),
            series_length: owned(
                "A series is a burst of RAW frames written straight to storage. A long series on a hot phone may get gaps; every gap is recorded.",
            ),
            denoise_policy: owned(
                "Auto pauses preview denoise in bright light while keeping single photos full. Manual controls every layer directly.",
            ),
            denoise_auto_preset: owned(
                "Balanced fits everyday light. Quality delays bypass in shadows. Eco saves battery sooner in daylight.",
            ),
            denoise_preview_mode: owned(
                "Denoise for live viewfinder and video. Chroma 3×3 cleans color noise cleanly at 60 fps; 5×5 modes increase power use.",
            ),
            denoise_photo_mode: owned(
                "Denoise for still capture. Bilateral cleans both luma and chroma; Chroma only leaves raw luma grain untouched.",
            ),
            denoise_strength: owned(
                "Applies to preview, video, and photos. Light keeps more fine grain and texture; Strong cleans deeper in low light.",
            ),
        }
    }
}

impl Default for NoticeTexts {
    fn default() -> Self {
        Self {
            corrupt_file_set_aside: NoticeText::of(
                "Settings were reset",
                "The settings file was damaged. It was set aside and the defaults are used.",
            ),
            newer_schema_kept_untouched: NoticeText::of(
                "Settings from a newer version",
                "The settings file was written by a newer app. It is left untouched and changes are not saved.",
            ),
            save_failed: NoticeText::of(
                "Settings were not saved",
                "The last change could not be written. It works until the app closes.",
            ),
            legacy_white_imported: NoticeText::of(
                "White balance choices imported",
                "Your earlier white balance choices were moved into these settings.",
            ),
            saves_refused: NoticeText::of(
                "Changes are not saved",
                "The settings file cannot be written, so changes last only until the app closes.",
            ),
            in_memory_only: NoticeText::of(
                "Settings are not stored",
                "Settings could not be loaded from storage. Changes last only until the app closes.",
            ),
        }
    }
}
