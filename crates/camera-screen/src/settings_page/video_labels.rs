//! Перевод значений видео-настроек в подписи страницы `Settings → Video ›`.

use video_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioFormat, AudioPipelineMode, AudioSourceKind, BitratePreset, HdrStandard,
    HorizonBehavior, LowSpaceWarningThreshold, Mp4MuxerBackend, PanResponseCurve, PcmBitDepth, PipAspectRatio,
    StabilizationMode, StorageAvailability, StorageDestination, VideoCodec, VideoColorMode, VideoColorProfile,
    VideoFps, VideoResolution, WindFilterHpf,
};

use super::slider::fill_value;
use super::video_text::VideoValueTexts;
use crate::video::VideoFacts;

pub(super) fn resolution_name(values: &VideoValueTexts, res: VideoResolution) -> &str {
    match res {
        VideoResolution::P720 => &values.res_720p,
        VideoResolution::P1080 => &values.res_1080p,
        VideoResolution::Uhd4K => &values.res_4k,
    }
}

pub(super) fn fps_name(values: &VideoValueTexts, fps: VideoFps) -> &str {
    match fps {
        VideoFps::Fps24 => &values.fps_24,
        VideoFps::Fps30 => &values.fps_30,
        VideoFps::Fps50 => &values.fps_50,
        VideoFps::Fps60 => &values.fps_60,
        VideoFps::Fps120 => &values.fps_120,
    }
}

pub(super) fn color_mode_name(values: &VideoValueTexts, mode: VideoColorMode) -> &str {
    match mode {
        VideoColorMode::Sdr => &values.color_sdr,
        VideoColorMode::Hdr => &values.color_hdr,
        VideoColorMode::Log => &values.color_log,
    }
}

pub(super) fn hdr_standard_name(values: &VideoValueTexts, standard: HdrStandard) -> &str {
    match standard {
        HdrStandard::Hlg => &values.hdr_hlg,
        HdrStandard::Pq => &values.hdr_pq,
    }
}

pub(super) fn codec_name(values: &VideoValueTexts, codec: VideoCodec, color: VideoColorProfile) -> &str {
    if color.requires_10_bit() {
        &values.codec_hevc_10bit
    } else {
        match codec {
            VideoCodec::Hevc => &values.codec_hevc,
            VideoCodec::H264 => &values.codec_h264,
        }
    }
}

pub(super) fn bitrate_preset_name(values: &VideoValueTexts, preset: BitratePreset) -> String {
    match preset {
        BitratePreset::Social => values.bitrate_social.clone(),
        BitratePreset::YouTube => values.bitrate_youtube.clone(),
        BitratePreset::Standard => values.bitrate_standard.clone(),
        BitratePreset::High => values.bitrate_high.clone(),
        BitratePreset::Maximum => values.bitrate_maximum.clone(),
        BitratePreset::ManualMbps(_) => values.bitrate_manual.clone(),
    }
}

/// Название режима стабилизации. `Horizon` называется по тому, как он реально держит горизонт на этом разрешении
/// (`horizon` — из `video_contract::explain_video_profile`): выравнивание ±31° в `4K`, полный 360° в `1080p/720p`.
pub(super) fn stabilization_mode_name(
    values: &VideoValueTexts,
    mode: StabilizationMode,
    horizon: HorizonBehavior,
) -> &str {
    match mode {
        StabilizationMode::Off => &values.stab_off,
        StabilizationMode::Standard => &values.stab_standard,
        StabilizationMode::Action => &values.stab_action,
        StabilizationMode::Horizon => match horizon {
            HorizonBehavior::Full360Lock => &values.stab_horizon_lock,
            // `Disabled` при выбранном `Horizon` не бывает (резолвер); честнее назвать меньшее обещание.
            HorizonBehavior::Leveling | HorizonBehavior::Disabled => &values.stab_horizon_leveling,
        },
    }
}

pub(super) fn pan_response_name(values: &VideoValueTexts, pan: PanResponseCurve) -> &str {
    match pan {
        PanResponseCurve::AdaptiveRelease => &values.pan_adaptive,
        PanResponseCurve::LockedHold => &values.pan_locked,
    }
}

pub(super) fn audio_pipeline_name(values: &VideoValueTexts, pipeline: AudioPipelineMode) -> &str {
    match pipeline {
        AudioPipelineMode::OwnDsp => &values.audio_own_dsp,
        AudioPipelineMode::Vendor => &values.audio_vendor,
    }
}

pub(super) fn audio_format_name(values: &VideoValueTexts, format: AudioFormat) -> &str {
    match format {
        AudioFormat::Aac { .. } => &values.audio_aac_short,
        AudioFormat::WavLpcm { .. } => &values.audio_wav_short,
    }
}

pub(super) fn aac_bitrate_name(values: &VideoValueTexts, kbps: AacBitrateKbps) -> &str {
    match kbps {
        AacBitrateKbps::Kbps128 => &values.aac_128,
        AacBitrateKbps::Kbps192 => &values.aac_192,
        AacBitrateKbps::Kbps256 => &values.aac_256,
        AacBitrateKbps::Kbps320 => &values.aac_320,
    }
}

pub(super) fn wav_depth_name(values: &VideoValueTexts, bits: PcmBitDepth) -> &str {
    match bits {
        PcmBitDepth::Bits16 => &values.wav_16bit,
        PcmBitDepth::Bits24 => &values.wav_24bit,
    }
}

pub(super) fn audio_quality_summary(values: &VideoValueTexts, format: AudioFormat) -> &str {
    match format {
        AudioFormat::Aac { bitrate_kbps } => aac_bitrate_name(values, bitrate_kbps),
        AudioFormat::WavLpcm { bits } => wav_depth_name(values, bits),
    }
}

pub(super) fn mp4_muxer_name(values: &VideoValueTexts, muxer: Mp4MuxerBackend) -> &str {
    match muxer {
        Mp4MuxerBackend::SystemMediaMuxer => &values.muxer_system,
        Mp4MuxerBackend::RustIsomMuxer => &values.muxer_rust,
    }
}

pub(super) fn audio_source_name(values: &VideoValueTexts, source: AudioSourceKind) -> &str {
    match source {
        AudioSourceKind::Auto => &values.mic_auto,
        AudioSourceKind::BuiltIn => &values.mic_built_in,
        AudioSourceKind::UsbC => &values.mic_usb_c,
        AudioSourceKind::Bluetooth => &values.mic_bluetooth,
    }
}

pub(super) fn wind_hpf_name(values: &VideoValueTexts, hpf: WindFilterHpf) -> &str {
    match hpf {
        WindFilterHpf::Off => &values.wind_off,
        WindFilterHpf::Hz80 => &values.wind_80,
        WindFilterHpf::Hz120 => &values.wind_120,
    }
}

pub(super) fn channels_name(values: &VideoValueTexts, ch: AudioChannelLayout) -> &str {
    match ch {
        AudioChannelLayout::Mono => &values.channels_mono,
        AudioChannelLayout::Stereo => &values.channels_stereo,
    }
}

pub(super) fn pip_shape_name(values: &VideoValueTexts, shape: PipAspectRatio) -> &str {
    match shape {
        PipAspectRatio::Card3x4 => &values.pip_card_3x4,
        PipAspectRatio::MatchFrame => &values.pip_match_frame,
    }
}

pub(super) fn low_space_name(values: &VideoValueTexts, threshold: LowSpaceWarningThreshold) -> &str {
    match threshold {
        LowSpaceWarningThreshold::Gb2 => &values.space_2gb,
        LowSpaceWarningThreshold::Gb5 => &values.space_5gb,
        LowSpaceWarningThreshold::Gb10 => &values.space_10gb,
    }
}

/// Краткая подпись текущего места сохранения с живым статусом носителя (`USB OTG` / папка SAF).
///
/// Показываются только факты проверки **этого** места записи (`VideoFacts::storage_availability_for`): после смены
/// папки A → B статус A не подписывает B. До первой проверки (или пока проверка не догнала новое место) —
/// «Checking…», а не выдуманное «Connected».
pub(super) fn storage_destination_summary(
    values: &VideoValueTexts,
    dest: &StorageDestination,
    facts: &VideoFacts,
) -> String {
    let availability = facts.storage_availability_for(dest);
    match dest {
        StorageDestination::DefaultMediaStore => values.storage_dcim.clone(),
        StorageDestination::CustomSafFolder(_) => {
            fill_value(&values.storage_folder_summary, &folder_status(values, availability))
        }
        StorageDestination::UsbOtgSaf(_) => fill_value(&values.storage_usb_summary, &usb_status(values, availability)),
    }
}

/// Статус папки SAF по последней проверке носителя.
fn folder_status(values: &VideoValueTexts, availability: Option<&StorageAvailability>) -> String {
    match availability {
        Some(StorageAvailability::Ready { label, .. }) => ready_status(values, label),
        Some(StorageAvailability::CustomFolderUnavailable { .. }) => values.storage_unavailable.clone(),
        Some(StorageAvailability::InsufficientSpace { .. }) => values.storage_no_space.clone(),
        // Статус USB-тома — от прежнего места записи: к папке не относится.
        Some(StorageAvailability::ExternalStorageUnavailable { .. }) | None => values.storage_checking.clone(),
    }
}

/// Статус USB OTG по последней проверке носителя.
fn usb_status(values: &VideoValueTexts, availability: Option<&StorageAvailability>) -> String {
    match availability {
        Some(StorageAvailability::Ready {
            label,
            is_removable_usb: true,
            ..
        }) => ready_status(values, label),
        Some(StorageAvailability::ExternalStorageUnavailable { .. }) => values.storage_disconnected.clone(),
        Some(StorageAvailability::InsufficientSpace { .. }) => values.storage_no_space.clone(),
        // Готовый не-USB том или недоступная папка — факты прежнего места записи: ждём проверку USB.
        Some(StorageAvailability::Ready { .. } | StorageAvailability::CustomFolderUnavailable { .. }) | None => {
            values.storage_checking.clone()
        }
    }
}

/// Готовый носитель подписывается своим именем; без имени — «Connected».
fn ready_status(values: &VideoValueTexts, label: &str) -> String {
    if label.is_empty() {
        values.storage_connected.clone()
    } else {
        label.to_owned()
    }
}
