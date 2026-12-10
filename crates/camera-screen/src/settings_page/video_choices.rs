//! Подстраницы вариантов раздела `Settings → Video ›`: галочка у выбранного значения,
//! честный вызов SAF-пикера для папки/USB OTG и пояснения момента вступления в силу.

use settings_contract::{ApplyMoment, SettingChange, SettingItem, VideoQuickChoice};
use ui_kit::list::RowAccessory;
use video_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioFormatKind, AudioPipelineMode, AudioSourceKind, BitratePreset,
    HdrStandard, HorizonBehavior, LowSpaceWarningThreshold, ManualBitrateMbps, Mp4MuxerBackend, PanResponseCurve,
    PcmBitDepth, PipAspectRatio, StabilizationMode, StorageDestination, VideoCodec, VideoColorMode, VideoColorProfile,
    VideoFps, VideoResolution, WindFilterHpf,
};

use super::content::{GroupContent, RowContent, RowIntent, SafPickerTarget};
use super::pages::{PageInputs, check_of};
use super::{video_explain, video_labels};
use crate::video::stabilization_unavailable_caption;

fn option_row(label: impl Into<String>, selected: bool, change: SettingChange) -> RowContent {
    RowContent {
        label: label.into(),
        value: None,
        accessory: check_of(selected),
        intent: RowIntent::Choose(change),
    }
}

/// Строка варианта, который сейчас выбрать нельзя: без галочки и без нажатия, вместо галочки — короткое значение.
fn unavailable_row(label: impl Into<String>, value: &str) -> RowContent {
    RowContent {
        label: label.into(),
        value: Some(value.to_owned()),
        accessory: RowAccessory::None,
        intent: RowIntent::Inert,
    }
}

fn single_group(rows: Vec<RowContent>, footnote: String) -> Vec<GroupContent> {
    vec![GroupContent {
        caption: None,
        rows,
        footnote: Some(footnote),
    }]
}

fn footnote_for(inputs: &PageInputs<'_>, moment: ApplyMoment, explanation: &str) -> String {
    let footnotes = &inputs.config.text.footnotes;
    match moment {
        ApplyMoment::Immediately => explanation.to_owned(),
        ApplyMoment::NextShot => format!("{explanation} {}", footnotes.next_shot),
        ApplyMoment::NextRecording => format!("{explanation} {}", footnotes.next_recording),
        ApplyMoment::NextLaunch => format!("{explanation} {}", footnotes.next_launch),
    }
}

/// Подстраница стандарта HDR (`HLG 10-bit` vs `HDR10 PQ`): предпочтение для всех HDR-профилей.
pub(super) fn hdr_standard_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let vtext = &inputs.config.text.video;
    let current = inputs.settings.video.hdr_standard;
    let rows = [HdrStandard::Hlg, HdrStandard::Pq]
        .into_iter()
        .map(|standard| {
            option_row(
                video_labels::hdr_standard_name(&vtext.values, standard),
                current == standard,
                SettingChange::VideoHdrStandard(standard),
            )
        })
        .collect();
    single_group(
        rows,
        footnote_for(inputs, ApplyMoment::NextRecording, &vtext.footnotes.hdr_standard),
    )
}

/// Подстраница качества звука (`AAC Bitrate` в режиме AAC или `WAV Bit Depth` в режиме WAV). Галочка — у
/// запомненного качества этого формата (`VideoSettings::audio_quality`): у другого формата оно не теряется.
pub(super) fn audio_quality_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let vtext = &inputs.config.text.video;
    let video = &inputs.settings.video;
    let quality = video.audio_quality;
    let rows = match video.audio.format.kind() {
        AudioFormatKind::Aac => AacBitrateKbps::ALL
            .into_iter()
            .map(|kbps| {
                option_row(
                    video_labels::aac_bitrate_name(&vtext.values, kbps),
                    quality.aac_bitrate == kbps,
                    SettingChange::VideoAacBitrate(kbps),
                )
            })
            .collect(),
        AudioFormatKind::WavLpcm => PcmBitDepth::ALL
            .into_iter()
            .map(|depth| {
                option_row(
                    video_labels::wav_depth_name(&vtext.values, depth),
                    quality.wav_depth == depth,
                    SettingChange::VideoWavBitDepth(depth),
                )
            })
            .collect(),
    };
    single_group(
        rows,
        footnote_for(inputs, ApplyMoment::NextRecording, &vtext.footnotes.audio_quality),
    )
}

/// Подстраница выбора места сохранения (`DCIM/Camera`, папка SAF, `USB OTG`).
pub(super) fn storage_destination_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let vtext = &inputs.config.text.video;
    let values = &vtext.values;
    let notes = &vtext.footnotes;
    let video = &inputs.settings.video;
    let dcim_selected = matches!(video.storage, StorageDestination::DefaultMediaStore);
    let custom_selected = matches!(video.storage, StorageDestination::CustomSafFolder(_));
    let usb_selected = matches!(video.storage, StorageDestination::UsbOtgSaf(_));
    let rows = vec![
        option_row(
            &values.storage_dcim,
            dcim_selected,
            SettingChange::VideoStorageDestination(StorageDestination::DefaultMediaStore),
        ),
        RowContent {
            label: values.storage_custom_folder.clone(),
            value: custom_selected
                .then(|| video_labels::storage_destination_summary(values, &video.storage, inputs.video_facts)),
            accessory: if custom_selected {
                check_of(true)
            } else {
                RowAccessory::Chevron
            },
            intent: RowIntent::RequestSafPicker(SafPickerTarget::CustomFolder),
        },
        RowContent {
            label: values.storage_usb_otg.clone(),
            value: usb_selected
                .then(|| video_labels::storage_destination_summary(values, &video.storage, inputs.video_facts)),
            accessory: if usb_selected {
                check_of(true)
            } else {
                RowAccessory::Chevron
            },
            intent: RowIntent::RequestSafPicker(SafPickerTarget::UsbOtg),
        },
    ];
    let explanation = match inputs.saf_notice {
        Some(notice) => notice.text(vtext).to_owned(),
        None => notes.storage_destination.clone(),
    };
    single_group(rows, footnote_for(inputs, ApplyMoment::NextRecording, &explanation))
}

/// Подстраницы вариантов `SettingItem::Video*`; `None` — пункт не относится к разделу видео.
pub(super) fn video_choice_groups(inputs: &PageInputs<'_>, item: SettingItem) -> Option<Vec<GroupContent>> {
    let vtext = &inputs.config.text.video;
    let values = &vtext.values;
    let notes = &vtext.footnotes;
    let video = &inputs.settings.video;
    let defaults = &inputs.settings.video_defaults;
    let moment = item.apply_moment();

    let groups = match item {
        // Быстрые переключатели: страница выбирает УМОЛЧАНИЕ, галочка — у умолчания (решение 09.12.2026, пункт A).
        SettingItem::VideoResolution => {
            let rows = VideoResolution::ALL
                .into_iter()
                .map(|res| {
                    option_row(
                        video_labels::resolution_name(values, res),
                        defaults.resolution == res,
                        SettingChange::VideoDefault(VideoQuickChoice::Resolution(res)),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.resolution))
        }
        SettingItem::VideoFps => {
            let rows = VideoFps::STANDARD_ALL
                .into_iter()
                .map(|fps| {
                    option_row(
                        video_labels::fps_name(values, fps),
                        defaults.fps == fps,
                        SettingChange::VideoDefault(VideoQuickChoice::Fps(fps)),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.fps))
        }
        SettingItem::VideoColorProfile => {
            // Режим цвета и стандарт HDR — две настройки: «HDR» берёт предпочтённый стандарт (`HDR standard ›`).
            let rows = [VideoColorMode::Sdr, VideoColorMode::Hdr, VideoColorMode::Log]
                .into_iter()
                .map(|mode| {
                    option_row(
                        video_labels::color_mode_name(values, mode),
                        defaults.color.mode() == mode,
                        SettingChange::VideoDefault(VideoQuickChoice::ColorMode(mode)),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.color))
        }
        SettingItem::VideoCodec => {
            let rows = [VideoCodec::Hevc, VideoCodec::H264]
                .into_iter()
                .map(|codec| {
                    option_row(
                        video_labels::codec_name(values, codec, VideoColorProfile::Sdr8Rec709),
                        video.codec == codec,
                        SettingChange::VideoCodec(codec),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.codec))
        }
        SettingItem::VideoBitratePreset => {
            let current_manual = match video.bitrate_preset {
                BitratePreset::ManualMbps(value) => value,
                _ => ManualBitrateMbps::default(),
            };
            let rows = vec![
                option_row(
                    &values.bitrate_social,
                    video.bitrate_preset == BitratePreset::Social,
                    SettingChange::VideoBitratePreset(BitratePreset::Social),
                ),
                option_row(
                    &values.bitrate_youtube,
                    video.bitrate_preset == BitratePreset::YouTube,
                    SettingChange::VideoBitratePreset(BitratePreset::YouTube),
                ),
                option_row(
                    &values.bitrate_standard,
                    video.bitrate_preset == BitratePreset::Standard,
                    SettingChange::VideoBitratePreset(BitratePreset::Standard),
                ),
                option_row(
                    &values.bitrate_high,
                    video.bitrate_preset == BitratePreset::High,
                    SettingChange::VideoBitratePreset(BitratePreset::High),
                ),
                option_row(
                    &values.bitrate_maximum,
                    video.bitrate_preset == BitratePreset::Maximum,
                    SettingChange::VideoBitratePreset(BitratePreset::Maximum),
                ),
                option_row(
                    &values.bitrate_manual,
                    matches!(video.bitrate_preset, BitratePreset::ManualMbps(_)),
                    SettingChange::VideoBitratePreset(BitratePreset::ManualMbps(current_manual)),
                ),
            ];
            single_group(rows, footnote_for(inputs, moment, &notes.bitrate_preset))
        }
        SettingItem::VideoStabilizationMode => {
            // `Horizon` назван по тому, как он реально держит горизонт на разрешении по умолчанию.
            let horizon = horizon_behavior_at_default_resolution(inputs);
            let mut unavailable_reason = None;
            let rows = StabilizationMode::ALL
                .into_iter()
                .map(|mode| {
                    let name = video_labels::stabilization_mode_name(values, mode, horizon);
                    // Режим, который формат умолчаний не держит (`Horizon` в 4K на 50/60 к/с), — неактивная строка:
                    // галочки и нажатия нет, причина — в сноске (решение владельца 10.12.2026).
                    match defaults.stabilization_availability(mode).unavailable_reason() {
                        Some(reason) => {
                            unavailable_reason = Some(reason);
                            unavailable_row(name, &values.stab_horizon_unavailable)
                        }
                        None => option_row(
                            name,
                            defaults.stabilization == mode,
                            SettingChange::VideoDefault(VideoQuickChoice::Stabilization(mode)),
                        ),
                    }
                })
                .collect();
            let explanation = match unavailable_reason {
                Some(reason) => format!(
                    "{} {}.",
                    notes.stabilization_mode,
                    stabilization_unavailable_caption(reason)
                ),
                None => notes.stabilization_mode.clone(),
            };
            single_group(rows, footnote_for(inputs, moment, &explanation))
        }
        SettingItem::VideoStabilizationPanResponse => {
            let rows = PanResponseCurve::ALL
                .into_iter()
                .map(|pan| {
                    option_row(
                        video_labels::pan_response_name(values, pan),
                        video.stabilization.pan_response == pan,
                        SettingChange::VideoStabilizationPanResponse(pan),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.stabilization_pan_response))
        }
        SettingItem::VideoAudioPipeline => {
            let rows = AudioPipelineMode::ALL
                .into_iter()
                .map(|pipeline| {
                    option_row(
                        video_labels::audio_pipeline_name(values, pipeline),
                        video.audio.pipeline == pipeline,
                        SettingChange::VideoAudioPipeline(pipeline),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.audio_pipeline))
        }
        SettingItem::VideoAudioFormat => {
            // Вид формата: качество каждый формат берёт своё запомненное (`VideoSettings::audio_quality`).
            let current = video.audio.format.kind();
            let rows = [
                (AudioFormatKind::Aac, &values.audio_aac_full),
                (AudioFormatKind::WavLpcm, &values.audio_wav_full),
            ]
            .into_iter()
            .map(|(kind, label)| option_row(label, current == kind, SettingChange::VideoAudioFormatKind(kind)))
            .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.audio_format))
        }
        SettingItem::VideoMp4Muxer => {
            let rows = [Mp4MuxerBackend::SystemMediaMuxer, Mp4MuxerBackend::RustIsomMuxer]
                .into_iter()
                .map(|muxer| {
                    option_row(
                        video_labels::mp4_muxer_name(values, muxer),
                        video.mp4_muxer == muxer,
                        SettingChange::VideoMp4Muxer(muxer),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.mp4_muxer))
        }
        SettingItem::VideoAudioSource => {
            let rows = AudioSourceKind::ALL
                .into_iter()
                .map(|source| {
                    option_row(
                        video_labels::audio_source_name(values, source),
                        video.audio.source == source,
                        SettingChange::VideoAudioSource(source),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.audio_source))
        }
        SettingItem::VideoAudioWindHpf => {
            let rows = WindFilterHpf::ALL
                .into_iter()
                .map(|hpf| {
                    option_row(
                        video_labels::wind_hpf_name(values, hpf),
                        video.audio.dsp.wind_hpf == hpf,
                        SettingChange::VideoAudioWindHpf(hpf),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.audio_wind_hpf))
        }
        SettingItem::VideoAudioChannels => {
            let rows = [AudioChannelLayout::Stereo, AudioChannelLayout::Mono]
                .into_iter()
                .map(|ch| {
                    option_row(
                        video_labels::channels_name(values, ch),
                        video.audio.dsp.channels == ch,
                        SettingChange::VideoAudioChannels(ch),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.audio_channels))
        }
        SettingItem::VideoDualCamPipAspect => {
            let rows = PipAspectRatio::ALL
                .into_iter()
                .map(|aspect| {
                    option_row(
                        video_labels::pip_shape_name(values, aspect),
                        video.dual_cam.pip.aspect == aspect,
                        SettingChange::VideoDualCamPipAspect(aspect),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.dual_cam_pip_shape))
        }
        SettingItem::VideoLowSpaceWarning => {
            let rows = LowSpaceWarningThreshold::ALL
                .into_iter()
                .map(|threshold| {
                    option_row(
                        video_labels::low_space_name(values, threshold),
                        video.low_space_warning == threshold,
                        SettingChange::VideoLowSpaceWarning(threshold),
                    )
                })
                .collect();
            single_group(rows, footnote_for(inputs, moment, &notes.low_space_warning))
        }
        _ => return None,
    };
    Some(groups)
}

/// Как держал бы горизонт режим `Horizon` на разрешении по умолчанию (тот же расчёт, что у записи).
fn horizon_behavior_at_default_resolution(inputs: &PageInputs<'_>) -> HorizonBehavior {
    let mut video = video_explain::video_as_defaults(inputs.settings);
    video.stabilization.mode = StabilizationMode::Horizon;
    video_explain::explain_page_video(inputs, &video).horizon.effective
}
