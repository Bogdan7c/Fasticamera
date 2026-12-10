//! Тексты раздела `Settings → Video ›` (английские умолчания `[spec]` + пояснения `[estimate]`).
//!
//! Все строки вынесены в конфиг экрана (`SettingsPageConfig`) и проверяются тестами на наличие
//! каждого символа в запечённом атласе `crates/ui-draw/assets/bake.json`.

use serde::{Deserialize, Serialize};

fn owned(text: &str) -> String {
    text.to_owned()
}

/// Тексты подстраницы `Settings → Video ›`, подгрупп и вариантов выбора.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoSettingsText {
    /// Заголовок экрана `Video` и строка входа в разделе настроек.
    pub page_title: String,
    /// Заголовок подстраницы выбора стандарта HDR (`HLG` / `HDR10 PQ`).
    pub hdr_standard_title: String,
    /// Заголовок подстраницы выбора качества звука (`AAC Bitrate` / `WAV Bit Depth`).
    pub audio_quality_title: String,
    /// Подписи 5 подгрупп внутри `Settings → Video ›`.
    pub groups: VideoGroupCaptions,
    /// Названия строк внутри `Settings → Video ›`.
    pub items: VideoItemLabels,
    /// Подписи вариантов и статусов.
    pub values: VideoValueTexts,
    /// Пояснения под группами и подстраницами.
    pub footnotes: VideoFootnoteTexts,
}

/// Подписи 5 подгрупп раздела `Settings → Video ›`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoGroupCaptions {
    pub format_codec: String,
    pub stabilization_camera: String,
    pub audio: String,
    pub dual_cam_storage: String,
    pub preserve: String,
}

/// Названия пунктов меню раздела `Video`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoItemLabels {
    pub resolution: String,
    pub fps: String,
    pub color: String,
    pub hdr_standard: String,
    pub view_assist: String,
    pub codec: String,
    pub bitrate_preset: String,
    pub manual_bitrate_mbps: String,
    pub stabilization_mode: String,
    pub stabilization_sensitivity: String,
    pub stabilization_pan_response: String,
    pub motion_shutter_cap: String,
    pub auto_low_light_fps: String,
    pub lock_camera: String,
    pub record_sound: String,
    pub audio_pipeline: String,
    pub audio_format: String,
    pub aac_bitrate: String,
    pub wav_bit_depth: String,
    pub mp4_muxer: String,
    pub audio_source: String,
    pub audio_gain_db: String,
    pub audio_wind_hpf: String,
    pub audio_limiter: String,
    pub audio_channels: String,
    pub dual_cam_pip_shape: String,
    pub storage_destination: String,
    pub low_space_warning: String,
    pub preserve_format: String,
    pub preserve_color: String,
    pub preserve_stabilization: String,
}

/// Подписи вариантов видео-настроек.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoValueTexts {
    pub res_720p: String,
    pub res_1080p: String,
    pub res_4k: String,
    pub fps_24: String,
    pub fps_30: String,
    pub fps_50: String,
    pub fps_60: String,
    pub fps_120: String,
    pub color_sdr: String,
    pub color_hdr: String,
    pub color_log: String,
    pub hdr_hlg: String,
    pub hdr_pq: String,
    pub codec_hevc: String,
    pub codec_hevc_10bit: String,
    pub codec_h264: String,
    pub bitrate_social: String,
    pub bitrate_youtube: String,
    pub bitrate_standard: String,
    pub bitrate_high: String,
    pub bitrate_maximum: String,
    pub bitrate_manual: String,
    pub stab_off: String,
    pub stab_standard: String,
    pub stab_action: String,
    /// `Horizon` там, где он выравнивает наклон в пределах запаса сенсора (`4K`).
    pub stab_horizon_leveling: String,
    /// `Horizon` там, где он держит горизонт на полные 360° (`1080p`, `720p`).
    pub stab_horizon_lock: String,
    /// Значение строки `Horizon`, пока формат записи его не держит (`4K` на `50/60 к/с`); причина — в сноске.
    pub stab_horizon_unavailable: String,
    pub pan_adaptive: String,
    pub pan_locked: String,
    pub audio_own_dsp: String,
    pub audio_vendor: String,
    pub audio_aac_short: String,
    pub audio_aac_full: String,
    pub audio_wav_short: String,
    pub audio_wav_full: String,
    pub aac_128: String,
    pub aac_192: String,
    pub aac_256: String,
    pub aac_320: String,
    pub wav_16bit: String,
    pub wav_24bit: String,
    pub muxer_system: String,
    pub muxer_rust: String,
    pub mic_auto: String,
    pub mic_built_in: String,
    pub mic_usb_c: String,
    pub mic_bluetooth: String,
    pub wind_off: String,
    pub wind_80: String,
    pub wind_120: String,
    pub channels_mono: String,
    pub channels_stereo: String,
    pub pip_card_3x4: String,
    pub pip_match_frame: String,
    pub storage_dcim: String,
    pub storage_custom_folder: String,
    pub storage_usb_otg: String,
    pub storage_connected: String,
    pub storage_disconnected: String,
    pub storage_unavailable: String,
    /// Статус носителя до первой проверки (или пока проверка не догнала новое место записи).
    pub storage_checking: String,
    /// Статус носителя, на котором не хватает места под запись.
    pub storage_no_space: String,
    /// Шаблон сводки папки SAF: `{value}` — имя тома или статус.
    pub storage_folder_summary: String,
    /// Шаблон сводки USB OTG: `{value}` — имя тома или статус.
    pub storage_usb_summary: String,
    /// Шаблон значения ручного битрейта: `{value}` — Мбит/с.
    pub manual_bitrate_value: String,
    /// Шаблон значения чувствительности стабилизации: `{value}` — проценты.
    pub sensitivity_value: String,
    /// Шаблон значения усиления звука: `{value}` — дБ со знаком.
    pub audio_gain_value: String,
    pub space_2gb: String,
    pub space_5gb: String,
    pub space_10gb: String,
}

/// Пояснения под группами и подстраницами видео.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoFootnoteTexts {
    pub codec_locked_10bit: String,
    /// «Соцсети» на этом формате не действуют — работает `Standard` (показывается только когда это так).
    pub bitrate_social_fallback: String,
    /// Потолок устройства срезал битрейт: `{value}` — то, что реально получит кодер.
    pub bitrate_device_limit: String,
    pub preserve_video: String,
    pub resolution: String,
    pub fps: String,
    pub color: String,
    pub hdr_standard: String,
    pub codec: String,
    pub bitrate_preset: String,
    pub stabilization_mode: String,
    pub stabilization_pan_response: String,
    /// Пояснение переключателя потолка выдержки (показывается под группой стабилизации).
    pub motion_shutter_cap: String,
    pub audio_pipeline: String,
    pub audio_format: String,
    pub audio_quality: String,
    pub mp4_muxer: String,
    pub audio_source: String,
    pub audio_wind_hpf: String,
    pub audio_channels: String,
    pub dual_cam_pip_shape: String,
    pub storage_destination: String,
    /// Для `USB OTG` выбран каталог на несъёмном томе (внутренняя память).
    pub storage_usb_not_removable: String,
    /// Том выбранного каталога не подключён или не смонтирован.
    pub storage_volume_not_mounted: String,
    /// В выбранном каталоге нельзя создавать файлы (или это не каталог).
    pub storage_folder_not_writable: String,
    /// Выбранную папку нельзя взять местом записи: проверка не удалась или пикер не ответил.
    pub storage_folder_unavailable: String,
    /// Введённое число прижато к максимуму: `{value}` — применённое значение.
    pub numeric_clamped_to_maximum: String,
    /// Введённое число прижато к минимуму: `{value}` — применённое значение.
    pub numeric_clamped_to_minimum: String,
    /// Введено не целое число.
    pub numeric_not_a_number: String,
    pub low_space_warning: String,
}

impl Default for VideoSettingsText {
    fn default() -> Self {
        Self {
            page_title: owned("Video"),
            hdr_standard_title: owned("HDR Standard"),
            audio_quality_title: owned("Audio Quality"),
            groups: VideoGroupCaptions::default(),
            items: VideoItemLabels::default(),
            values: VideoValueTexts::default(),
            footnotes: VideoFootnoteTexts::default(),
        }
    }
}

impl Default for VideoGroupCaptions {
    fn default() -> Self {
        Self {
            format_codec: owned("Format & Codec"),
            stabilization_camera: owned("Stabilization & Camera"),
            audio: owned("Audio"),
            dual_cam_storage: owned("Dual-Cam & Storage"),
            preserve: owned("Preserve Settings"),
        }
    }
}

impl Default for VideoItemLabels {
    fn default() -> Self {
        Self {
            resolution: owned("Resolution"),
            fps: owned("Frame rate"),
            color: owned("Color"),
            hdr_standard: owned("HDR standard"),
            view_assist: owned("LOG View Assist"),
            codec: owned("Codec"),
            bitrate_preset: owned("Bitrate"),
            manual_bitrate_mbps: owned("Manual bitrate"),
            stabilization_mode: owned("Stabilization"),
            stabilization_sensitivity: owned("Sensitivity"),
            stabilization_pan_response: owned("Pan response"),
            motion_shutter_cap: owned("Crisp motion shutter"),
            auto_low_light_fps: owned("Auto low-light FPS"),
            lock_camera: owned("Lock camera"),
            record_sound: owned("Recording sound"),
            audio_pipeline: owned("Audio system"),
            audio_format: owned("Audio format"),
            aac_bitrate: owned("AAC bitrate"),
            wav_bit_depth: owned("WAV depth"),
            mp4_muxer: owned("MP4 muxer"),
            audio_source: owned("Microphone"),
            audio_gain_db: owned("Input gain"),
            audio_wind_hpf: owned("Wind filter"),
            audio_limiter: owned("Clip limiter"),
            audio_channels: owned("Channels"),
            dual_cam_pip_shape: owned("PiP window shape"),
            storage_destination: owned("Save location"),
            low_space_warning: owned("Low-space warning"),
            preserve_format: owned("Video format"),
            preserve_color: owned("Color & LOG"),
            preserve_stabilization: owned("Stabilization"),
        }
    }
}

impl Default for VideoValueTexts {
    fn default() -> Self {
        Self {
            res_720p: owned("720p HD"),
            res_1080p: owned("1080p FHD"),
            res_4k: owned("4K UHD"),
            fps_24: owned("24 fps"),
            fps_30: owned("30 fps"),
            fps_50: owned("50 fps"),
            fps_60: owned("60 fps"),
            fps_120: owned("120 fps"),
            color_sdr: owned("SDR (Rec.709)"),
            color_hdr: owned("HDR (10-bit)"),
            color_log: owned("LOG (ACEScct)"),
            hdr_hlg: owned("HLG 10-bit"),
            hdr_pq: owned("HDR10 (PQ)"),
            codec_hevc: owned("HEVC (H.265)"),
            codec_hevc_10bit: owned("HEVC 10-bit"),
            codec_h264: owned("H.264 (AVC)"),
            bitrate_social: owned("Social"),
            bitrate_youtube: owned("YouTube"),
            bitrate_standard: owned("Standard"),
            bitrate_high: owned("High"),
            bitrate_maximum: owned("Maximum"),
            bitrate_manual: owned("Manual"),
            stab_off: owned("Off"),
            stab_standard: owned("Standard"),
            stab_action: owned("Action"),
            stab_horizon_leveling: owned("Horizon Leveling ±31°"),
            stab_horizon_lock: owned("Horizon Lock 360°"),
            stab_horizon_unavailable: owned("Unavailable"),
            pan_adaptive: owned("Adaptive"),
            pan_locked: owned("Locked hold"),
            audio_own_dsp: owned("Own DSP"),
            audio_vendor: owned("Vendor"),
            audio_aac_short: owned("AAC (.mp4)"),
            audio_aac_full: owned("AAC (.mp4)"),
            audio_wav_short: owned("WAV (.mov)"),
            audio_wav_full: owned("WAV LPCM (.mov)"),
            aac_128: owned("128 kbps"),
            aac_192: owned("192 kbps"),
            aac_256: owned("256 kbps"),
            aac_320: owned("320 kbps"),
            wav_16bit: owned("16-bit"),
            wav_24bit: owned("24-bit"),
            muxer_system: owned("Android MediaMuxer"),
            muxer_rust: owned("Own Rust ISOBMFF"),
            mic_auto: owned("Auto"),
            mic_built_in: owned("Built-in mics"),
            mic_usb_c: owned("USB-C mic"),
            mic_bluetooth: owned("Bluetooth"),
            wind_off: owned("Off"),
            wind_80: owned("80 Hz"),
            wind_120: owned("120 Hz"),
            channels_mono: owned("Mono"),
            channels_stereo: owned("Stereo"),
            pip_card_3x4: owned("3:4 Card"),
            pip_match_frame: owned("Match Frame"),
            storage_dcim: owned("DCIM/Camera"),
            storage_custom_folder: owned("Choose Folder..."),
            storage_usb_otg: owned("Choose USB OTG..."),
            storage_connected: owned("Connected"),
            storage_disconnected: owned("Disconnected"),
            storage_unavailable: owned("Unavailable"),
            storage_checking: owned("Checking…"),
            storage_no_space: owned("No space"),
            storage_folder_summary: owned("Folder · {value}"),
            storage_usb_summary: owned("USB · {value}"),
            manual_bitrate_value: owned("{value} Mbps"),
            sensitivity_value: owned("{value}%"),
            audio_gain_value: owned("{value} dB"),
            space_2gb: owned("2 GB"),
            space_5gb: owned("5 GB"),
            space_10gb: owned("10 GB"),
        }
    }
}

impl Default for VideoFootnoteTexts {
    fn default() -> Self {
        Self {
            codec_locked_10bit: owned("HDR and ACEScct LOG require HEVC 10-bit; H.264 supports 8-bit SDR only."),
            bitrate_social_fallback: owned("Social applies to 1080p SDR only; this format records with Standard."),
            bitrate_device_limit: owned("This format records at most {value}."),
            preserve_video: owned(
                "Keeps your quick screen choices across launches for enabled items instead of resetting to defaults.",
            ),
            resolution: owned("4K UHD captures full detail; 1080p enables 360-degree Horizon Lock."),
            fps: owned("Front camera records up to 30 fps. Dual-Cam records 24 or 30 fps with both cameras in sync."),
            color: owned(
                "SDR matches standard displays. HDR uses 10-bit Rec.2020. ACEScct LOG bypasses Look edits for grading.",
            ),
            hdr_standard: owned(
                "HLG plays cleanly on SDR and HDR screens; HDR10 (PQ) stores static mastering metadata.",
            ),
            codec: owned("HEVC gives smaller files and 10-bit HDR/LOG. H.264 supports 8-bit SDR only."),
            bitrate_preset: owned("Choose a target bitrate policy or Manual to set the bitrate directly."),
            stabilization_mode: owned(
                "Standard balances crop and smoothness. Action handles running. Horizon locks level (±31° in 4K, 360° in 1080p/720p).",
            ),
            stabilization_pan_response: owned(
                "Adaptive releases fast pans smoothly; Locked hold keeps tripod-like stiffness even on quick turns.",
            ),
            motion_shutter_cap: owned(
                "Shorter shutter in Action and Horizon for crisper motion; released in low light.",
            ),
            audio_pipeline: owned(
                "Own DSP uses unprocessed AAudio with Rust gain, limiter, and HPF. Vendor uses device CAMCORDER processing.",
            ),
            audio_format: owned("AAC writes .mp4 files. WAV writes uncompressed LPCM inside .mov via our Rust muxer."),
            audio_quality: owned("Higher bitrate or 24-bit depth keeps more detail in loud and quiet passages."),
            mp4_muxer: owned("Choose between Android MediaMuxer and our pure Rust ISOBMFF muxer for .mp4 AAC files."),
            audio_source: owned(
                "Built-in prevents accidental headset mic capture. Auto/USB-C preserve Bluetooth music playback.",
            ),
            audio_wind_hpf: owned("High-pass filter cuts low-frequency wind rumble before the limiter."),
            audio_channels: owned("Stereo captures left and right channels; Mono mixes to a single track."),
            dual_cam_pip_shape: owned(
                "3:4 Card matches iOS style. Match Frame follows the video: 9:16 upright, 16:9 sideways.",
            ),
            storage_destination: owned(
                "USB OTG writes directly to the drive without temp copies and blocks start if disconnected.",
            ),
            storage_usb_not_removable: owned(
                "This folder isn't on a removable USB OTG drive. Choose a folder on the USB drive.",
            ),
            storage_volume_not_mounted: owned("The drive with this folder isn't connected. Connect it and try again."),
            storage_folder_not_writable: owned("New files can't be created in this folder. Choose another one."),
            storage_folder_unavailable: owned("This folder can't be used for recording. Choose another one."),
            numeric_clamped_to_maximum: owned("Maximum {value}."),
            numeric_clamped_to_minimum: owned("Minimum {value}."),
            numeric_not_a_number: owned("Enter a whole number."),
            low_space_warning: owned(
                "Turns the remaining-time badge yellow below this threshold. Recording stops cleanly at 1 GB free.",
            ),
        }
    }
}
