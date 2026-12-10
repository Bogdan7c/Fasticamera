//! Сборка 5 подгрупп раздела `Settings → Video ›`:
//! 1. *Format & Codec* (`Resolution`, `FPS`, `Color`, `HDR Standard`, `View Assist`, `Codec`, `Bitrate`, `Manual`);
//! 2. *Stabilization & Camera* (`Stabilization`, `Sensitivity`, `Pan Response`, `Motion Shutter Cap`, `Auto Low Light FPS`, `Lock Camera`, `Sound`);
//! 3. *Audio* (`Engine`, `Format`, `AAC Bitrate / WAV Depth`, `MP4 Muxer`, `Microphone`, DSP: `Gain / HPF / Limiter / Channels`);
//! 4. *Dual-Cam & Storage* (`PiP Shape`, `Save Location` со статусом USB OTG, `Low Space Warning`);
//! 5. *Preserve Settings* (3 тумблера: формат, цвет, стабилизация).

use settings_contract::{
    AutoLowLightFpsSetting, LockCameraSetting, MotionShutterCapSetting, Preserve, SettingItem, VideoRecordSoundSetting,
    VideoSettings,
};
use ui_kit::list::{RowAccessory, SliderState, SwitchState};
use video_contract::{
    AudioFormat, AudioLimiterToggle, AudioPipelineMode, BitrateLimitOutcome, BitratePreset, BitratePresetOutcome,
    PresetFallbackReason, StabilizationMode, VideoBitrateKbps, VideoColorMode, VideoProfileExplanation, ViewAssistMode,
};

use super::content::{GroupContent, RowContent, RowIntent, ToggleTarget};
use super::pages::PageInputs;
use super::slider::{SliderTarget, SliderValue, fill_value};
use super::video_text::VideoValueTexts;
use super::{video_explain, video_labels};
use crate::settings_view::SettingsPage;

/// Килобит в мегабите (подпись применённого битрейта в Мбит/с, как у ручного битрейта).
const KBPS_PER_MBPS: f64 = 1_000.0;

fn switch_state(on: bool) -> SwitchState {
    if on { SwitchState::On } else { SwitchState::Off }
}

fn choice_row(item: SettingItem, label: &str, value: String) -> RowContent {
    RowContent {
        label: label.to_owned(),
        value: Some(value),
        accessory: RowAccessory::Chevron,
        intent: RowIntent::Open(SettingsPage::Choice(item)),
    }
}

fn subpage_row(page: SettingsPage, label: &str, value: String) -> RowContent {
    RowContent {
        label: label.to_owned(),
        value: Some(value),
        accessory: RowAccessory::Chevron,
        intent: RowIntent::Open(page),
    }
}

fn switch_row(label: &str, on: bool, target: ToggleTarget) -> RowContent {
    RowContent {
        label: label.to_owned(),
        value: None,
        accessory: RowAccessory::Switch(switch_state(on)),
        intent: RowIntent::Toggle(target),
    }
}

fn slider_row(label: &str, values: &VideoValueTexts, confirmed: SliderValue) -> RowContent {
    RowContent {
        label: label.to_owned(),
        value: Some(confirmed.value_text(values)),
        accessory: RowAccessory::Slider(SliderState::from_fraction(confirmed.fraction())),
        intent: RowIntent::Slider {
            target: confirmed.target(),
            confirmed,
        },
    }
}

/// Сноска группы из частей: уведомление ввода (первым — его ищут глазами), пояснения, момент вступления в силу.
fn joined_footnote(parts: &[&str]) -> Option<String> {
    let present: Vec<&str> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
    (!present.is_empty()).then(|| present.join(" "))
}

/// Текст уведомления ввода числа, если оно относится к ползунку `target`.
fn numeric_notice_for(inputs: &PageInputs<'_>, target: SliderTarget) -> String {
    inputs
        .numeric_notice
        .filter(|notice| notice.target == target)
        .map(|notice| notice.text(&inputs.config.text.video))
        .unwrap_or_default()
}

fn group(caption: &str, rows: Vec<RowContent>, footnote: Option<String>) -> GroupContent {
    GroupContent {
        caption: Some(caption.to_owned()),
        rows,
        footnote,
    }
}

/// Строит 5 подгрупп раздела `Settings → Video ›`.
///
/// Быстрые переключатели (разрешение, FPS, цвет, View Assist, режим стабилизации) показываются и меняются как
/// **умолчания** (`VideoDefault`), всё зависящее от них считается от умолчаний же (см. `video_explain`).
pub(super) fn video_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let video = video_explain::video_as_defaults(inputs.settings);
    let explanation = video_explain::explain_page_video(inputs, &video);
    vec![
        format_group(inputs, &video, &explanation),
        stabilization_group(inputs, &video, &explanation),
        audio_group(inputs, &video),
        storage_group(inputs, &video),
        preserve_group(inputs),
    ]
}

/// 1. Формат и кодек.
fn format_group(inputs: &PageInputs<'_>, video: &VideoSettings, explanation: &VideoProfileExplanation) -> GroupContent {
    let vtext = &inputs.config.text.video;
    let labels = &vtext.items;
    let values = &vtext.values;
    let notes = &vtext.footnotes;
    let mut rows = vec![
        choice_row(
            SettingItem::VideoResolution,
            &labels.resolution,
            video_labels::resolution_name(values, video.resolution).to_owned(),
        ),
        choice_row(
            SettingItem::VideoFps,
            &labels.fps,
            video_labels::fps_name(values, video.fps).to_owned(),
        ),
        choice_row(
            SettingItem::VideoColorProfile,
            &labels.color,
            video_labels::color_mode_name(values, video.color.mode()).to_owned(),
        ),
    ];
    if video.color.mode() == VideoColorMode::Hdr {
        rows.push(subpage_row(
            SettingsPage::VideoHdrStandard,
            &labels.hdr_standard,
            video_labels::hdr_standard_name(values, video.hdr_standard).to_owned(),
        ));
    }
    if video.color.mode() == VideoColorMode::Log {
        rows.push(switch_row(
            &labels.view_assist,
            video.view_assist == ViewAssistMode::Rec709Preview,
            ToggleTarget::VideoViewAssist,
        ));
    }
    // В HDR и ACEScct LOG кодек жёстко прибит на HEVC 10-bit без стрелки и с ясной сноской (решение A2).
    if video.color.requires_10_bit() {
        rows.push(RowContent {
            label: labels.codec.clone(),
            value: Some(video_labels::codec_name(values, video.codec, video.color).to_owned()),
            accessory: RowAccessory::None,
            intent: RowIntent::Inert,
        });
    } else {
        rows.push(choice_row(
            SettingItem::VideoCodec,
            &labels.codec,
            video_labels::codec_name(values, video.codec, video.color).to_owned(),
        ));
    }
    rows.push(choice_row(
        SettingItem::VideoBitratePreset,
        &labels.bitrate_preset,
        video_labels::bitrate_preset_name(values, video.bitrate_preset),
    ));
    let manual = matches!(video.bitrate_preset, BitratePreset::ManualMbps(_));
    if manual {
        // Плашка показывает выбранное число (его же двигает ручка и открывает клавиатура); что реально получит
        // кодер — в сноске, если потолок устройства его срезал.
        rows.push(slider_row(
            &labels.manual_bitrate_mbps,
            values,
            SliderTarget::VideoManualBitrateMbps.current_value(video),
        ));
    }

    let bitrate = &explanation.bitrate;
    let numeric_notice = numeric_notice_for(inputs, SliderTarget::VideoManualBitrateMbps);
    let codec_note = if video.color.requires_10_bit() {
        notes.codec_locked_10bit.as_str()
    } else {
        ""
    };
    let social_note = match bitrate.preset {
        BitratePresetOutcome::FellBack {
            reason: PresetFallbackReason::SocialOnlyFor1080pSdr,
            ..
        } => notes.bitrate_social_fallback.as_str(),
        BitratePresetOutcome::AsSelected => "",
    };
    let device_limit_note = if manual && bitrate.limit == BitrateLimitOutcome::ClampedToDeviceLimit {
        fill_value(
            &notes.bitrate_device_limit,
            &applied_mbps_text(values, bitrate.applied_kbps),
        )
    } else {
        String::new()
    };
    group(
        &vtext.groups.format_codec,
        rows,
        joined_footnote(&[
            &numeric_notice,
            codec_note,
            social_note,
            &device_limit_note,
            &inputs.config.text.footnotes.next_recording,
        ]),
    )
}

/// Применённый кодером битрейт словами («100 Mbps»): кбит/с → целые Мбит/с, как на плашке ручного битрейта.
fn applied_mbps_text(values: &VideoValueTexts, applied: VideoBitrateKbps) -> String {
    let mbps = (f64::from(applied.as_kbps()) / KBPS_PER_MBPS).round();
    fill_value(&values.manual_bitrate_value, &format!("{mbps:.0}"))
}

/// 2. Стабилизация и камера.
fn stabilization_group(
    inputs: &PageInputs<'_>,
    video: &VideoSettings,
    explanation: &VideoProfileExplanation,
) -> GroupContent {
    let vtext = &inputs.config.text.video;
    let labels = &vtext.items;
    let values = &vtext.values;
    let mut rows = vec![choice_row(
        SettingItem::VideoStabilizationMode,
        &labels.stabilization_mode,
        video_labels::stabilization_mode_name(values, video.stabilization.mode, explanation.horizon.effective)
            .to_owned(),
    )];
    if video.stabilization.mode != StabilizationMode::Off {
        rows.push(slider_row(
            &labels.stabilization_sensitivity,
            values,
            SliderTarget::VideoStabilizationSensitivity.current_value(video),
        ));
        rows.push(choice_row(
            SettingItem::VideoStabilizationPanResponse,
            &labels.stabilization_pan_response,
            video_labels::pan_response_name(values, video.stabilization.pan_response).to_owned(),
        ));
    }
    rows.push(switch_row(
        &labels.motion_shutter_cap,
        video.motion_shutter_cap == MotionShutterCapSetting::OnForActionAndHorizon,
        ToggleTarget::VideoMotionShutterCap,
    ));
    rows.push(switch_row(
        &labels.auto_low_light_fps,
        video.auto_low_light_fps == AutoLowLightFpsSetting::On,
        ToggleTarget::VideoAutoLowLightFps,
    ));
    rows.push(switch_row(
        &labels.lock_camera,
        video.lock_camera == LockCameraSetting::On,
        ToggleTarget::VideoLockCamera,
    ));
    rows.push(switch_row(
        &labels.record_sound,
        video.record_sound == VideoRecordSoundSetting::On,
        ToggleTarget::VideoRecordSound,
    ));
    let numeric_notice = numeric_notice_for(inputs, SliderTarget::VideoStabilizationSensitivity);
    group(
        &vtext.groups.stabilization_camera,
        rows,
        joined_footnote(&[&numeric_notice, &vtext.footnotes.motion_shutter_cap]),
    )
}

/// 3. Звук.
fn audio_group(inputs: &PageInputs<'_>, video: &VideoSettings) -> GroupContent {
    let vtext = &inputs.config.text.video;
    let labels = &vtext.items;
    let values = &vtext.values;
    let mut rows = vec![
        choice_row(
            SettingItem::VideoAudioPipeline,
            &labels.audio_pipeline,
            video_labels::audio_pipeline_name(values, video.audio.pipeline).to_owned(),
        ),
        choice_row(
            SettingItem::VideoAudioFormat,
            &labels.audio_format,
            video_labels::audio_format_name(values, video.audio.format).to_owned(),
        ),
    ];
    match video.audio.format {
        AudioFormat::Aac { .. } => {
            rows.push(subpage_row(
                SettingsPage::VideoAudioQuality,
                &labels.aac_bitrate,
                video_labels::audio_quality_summary(values, video.audio.format).to_owned(),
            ));
            rows.push(choice_row(
                SettingItem::VideoMp4Muxer,
                &labels.mp4_muxer,
                video_labels::mp4_muxer_name(values, video.mp4_muxer).to_owned(),
            ));
        }
        AudioFormat::WavLpcm { .. } => {
            rows.push(subpage_row(
                SettingsPage::VideoAudioQuality,
                &labels.wav_bit_depth,
                video_labels::audio_quality_summary(values, video.audio.format).to_owned(),
            ));
        }
    }
    rows.push(choice_row(
        SettingItem::VideoAudioSource,
        &labels.audio_source,
        video_labels::audio_source_name(values, video.audio.source).to_owned(),
    ));
    if video.audio.pipeline == AudioPipelineMode::OwnDsp {
        rows.push(slider_row(
            &labels.audio_gain_db,
            values,
            SliderTarget::VideoAudioGainDb.current_value(video),
        ));
        rows.push(choice_row(
            SettingItem::VideoAudioWindHpf,
            &labels.audio_wind_hpf,
            video_labels::wind_hpf_name(values, video.audio.dsp.wind_hpf).to_owned(),
        ));
        rows.push(switch_row(
            &labels.audio_limiter,
            video.audio.dsp.limiter == AudioLimiterToggle::On,
            ToggleTarget::VideoAudioLimiter,
        ));
        rows.push(choice_row(
            SettingItem::VideoAudioChannels,
            &labels.audio_channels,
            video_labels::channels_name(values, video.audio.dsp.channels).to_owned(),
        ));
    }
    let numeric_notice = numeric_notice_for(inputs, SliderTarget::VideoAudioGainDb);
    group(&vtext.groups.audio, rows, joined_footnote(&[&numeric_notice]))
}

/// 4. Dual-Cam и хранение.
fn storage_group(inputs: &PageInputs<'_>, video: &VideoSettings) -> GroupContent {
    let vtext = &inputs.config.text.video;
    let labels = &vtext.items;
    let values = &vtext.values;
    let rows = vec![
        choice_row(
            SettingItem::VideoDualCamPipAspect,
            &labels.dual_cam_pip_shape,
            video_labels::pip_shape_name(values, video.dual_cam.pip.aspect).to_owned(),
        ),
        subpage_row(
            SettingsPage::VideoStorageDestination,
            &labels.storage_destination,
            video_labels::storage_destination_summary(values, &video.storage, inputs.video_facts),
        ),
        choice_row(
            SettingItem::VideoLowSpaceWarning,
            &labels.low_space_warning,
            video_labels::low_space_name(values, video.low_space_warning).to_owned(),
        ),
    ];
    group(&vtext.groups.dual_cam_storage, rows, None)
}

/// Группа 5: сохранять быстрый выбор экрана VIDEO между запусками (Preserve Settings).
///
/// Тумблера «Audio system» нет: аудиосистема не быстрый переключатель, она всегда сохраняется как обычная настройка (решение 09.12.2026).
fn preserve_group(inputs: &PageInputs<'_>) -> GroupContent {
    let vtext = &inputs.config.text.video;
    let labels = &vtext.items;
    let preserve = &inputs.settings.preserve;
    let rows = vec![
        switch_row(
            &labels.preserve_format,
            preserve.video_format == Preserve::Keep,
            ToggleTarget::PreserveVideoFormat,
        ),
        switch_row(
            &labels.preserve_color,
            preserve.video_color == Preserve::Keep,
            ToggleTarget::PreserveVideoColor,
        ),
        switch_row(
            &labels.preserve_stabilization,
            preserve.video_stabilization == Preserve::Keep,
            ToggleTarget::PreserveVideoStabilization,
        ),
    ];
    group(
        &vtext.groups.preserve,
        rows,
        Some(vtext.footnotes.preserve_video.clone()),
    )
}
