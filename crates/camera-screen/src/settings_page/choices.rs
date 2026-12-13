//! Подстраницы вариантов: список с галочкой у текущего значения и пояснением (решение 355).
//!
//! Галочка всегда следует **снимку**, а не нажатию: нажатие только просит владельца изменить значение.

use settings_contract::{
    ALLOWED_TIMER_SECONDS, AppSettings, ApplyMoment, AutoDenoisePresetSetting, DenoiseModeSetting,
    DenoisePolicySetting, DenoiseStrengthSetting, DngModeSetting, EncoderQuality, EvRange, EvStep, FlickerProtection,
    LensShadingSetting, LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting, MediaFolder, MeteringOwner,
    PhotoFormat, SeriesLength, SettingChange, SettingItem, ShadingStrength, StartupPreset, ThumbSide, TimerSeconds,
    TimerSlotsDraft, UserPresetKey, WhiteFollowSpeed, WhiteOnReturn,
};

use super::content::{GroupContent, RowContent, RowIntent};
use super::labels;
use super::pages::{PageInputs, check_of};

/// Строка выбора: название, галочка у выбранного, нажатие просит применить `change`.
fn option_row(label: impl Into<String>, selected: bool, change: SettingChange) -> RowContent {
    RowContent {
        label: label.into(),
        value: None,
        accessory: check_of(selected),
        intent: RowIntent::Choose(change),
    }
}

/// Пояснение подстраницы: объяснение пункта и, если пункт действует не сразу, момент вступления в силу.
pub(super) fn footnote_of(inputs: &PageInputs<'_>, item: SettingItem, explanation: &str) -> String {
    let footnotes = &inputs.config.text.footnotes;
    match item.apply_moment() {
        ApplyMoment::Immediately => explanation.to_owned(),
        ApplyMoment::NextShot => format!("{explanation} {}", footnotes.next_shot),
        ApplyMoment::NextRecording => format!("{explanation} {}", footnotes.next_recording),
        ApplyMoment::NextLaunch => format!("{explanation} {}", footnotes.next_launch),
    }
}

fn single_group(rows: Vec<RowContent>, footnote: String) -> Vec<GroupContent> {
    vec![GroupContent {
        caption: None,
        rows,
        footnote: Some(footnote),
    }]
}

/// Страница вариантов пункта `item`.
pub(super) fn choice_groups(inputs: &PageInputs<'_>, item: SettingItem) -> Vec<GroupContent> {
    if let Some(video_groups) = super::video_choices::video_choice_groups(inputs, item) {
        return video_groups;
    }
    let text = &inputs.config.text;
    let values = &text.values;
    let settings = inputs.settings;
    let footnotes = &text.footnotes;
    match item {
        SettingItem::PhotoFormat => {
            let rows = [PhotoFormat::Heif, PhotoFormat::Jpeg]
                .into_iter()
                .map(|format| {
                    option_row(
                        labels::format_name(values, format),
                        settings.photo.format == format,
                        SettingChange::PhotoFormat(format),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.photo_format))
        }
        SettingItem::DngMode => {
            let rows = [DngModeSetting::Untouched, DngModeSetting::Cleaned]
                .into_iter()
                .map(|mode| {
                    option_row(
                        labels::dng_mode_name(values, mode),
                        settings.photo.dng_mode == mode,
                        SettingChange::DngMode(mode),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.dng_mode))
        }
        SettingItem::HeifQuality => single_group(
            quality_rows(
                &inputs.config.heif_qualities(),
                settings.photo.heif_quality,
                SettingChange::HeifQuality,
            ),
            footnote_of(inputs, item, &footnotes.heif_quality),
        ),
        SettingItem::JpegQuality => single_group(
            quality_rows(
                &inputs.config.jpeg_qualities(),
                settings.advanced.jpeg_quality,
                SettingChange::JpegQuality,
            ),
            footnote_of(inputs, item, &footnotes.jpeg_quality),
        ),
        SettingItem::Flicker => {
            let rows = [
                FlickerProtection::Off,
                FlickerProtection::Mains50Hz,
                FlickerProtection::Mains60Hz,
            ]
            .into_iter()
            .map(|flicker| {
                option_row(
                    labels::flicker_name(values, flicker),
                    settings.exposure.flicker == flicker,
                    SettingChange::Flicker(flicker),
                )
            })
            .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.flicker))
        }
        SettingItem::EvStep => {
            let rows = [EvStep::Third, EvStep::Half, EvStep::Whole]
                .into_iter()
                .map(|step| {
                    option_row(
                        labels::ev_step_name(values, step),
                        settings.exposure.ev_step == step,
                        SettingChange::EvStep(step),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.ev_step))
        }
        SettingItem::EvRange => {
            let rows = [EvRange::TwoStops, EvRange::ThreeStops]
                .into_iter()
                .map(|range| {
                    option_row(
                        labels::ev_range_name(values, range),
                        settings.exposure.ev_range == range,
                        SettingChange::EvRange(range),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.ev_range))
        }
        SettingItem::LowLightPriority => {
            let rows = [
                LowLightPrioritySetting::FrameRateFirst,
                LowLightPrioritySetting::ShutterFirst,
            ]
            .into_iter()
            .map(|priority| {
                option_row(
                    labels::low_light_priority_name(values, priority),
                    settings.exposure.low_light_priority == priority,
                    SettingChange::LowLightPriority(priority),
                )
            })
            .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.low_light_priority))
        }
        SettingItem::LowLightIsoThreshold => {
            let rows = [
                LowLightIsoThreshold::Iso200,
                LowLightIsoThreshold::Iso400,
                LowLightIsoThreshold::Iso800,
                LowLightIsoThreshold::Iso1600,
            ]
            .into_iter()
            .map(|threshold| {
                option_row(
                    labels::low_light_iso_threshold_name(values, threshold),
                    settings.exposure.low_light_iso_threshold == threshold,
                    SettingChange::LowLightIsoThreshold(threshold),
                )
            })
            .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.low_light_iso_threshold))
        }
        SettingItem::LowLightMaxShutter => {
            let rows = [
                LowLightMaxShutter::Fps30,
                LowLightMaxShutter::Fps20,
                LowLightMaxShutter::Fps15,
                LowLightMaxShutter::Fps10,
                LowLightMaxShutter::Fps5,
            ]
            .into_iter()
            .map(|limit| {
                option_row(
                    labels::low_light_max_shutter_name(values, limit),
                    settings.exposure.low_light_max_shutter == limit,
                    SettingChange::LowLightMaxShutter(limit),
                )
            })
            .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.low_light_max_shutter))
        }
        SettingItem::WhiteOnReturn => {
            let rows = [WhiteOnReturn::TakeFromPhone, WhiteOnReturn::KeepLast]
                .into_iter()
                .map(|rule| {
                    option_row(
                        labels::on_return_name(values, rule),
                        settings.white.on_return == rule,
                        SettingChange::WhiteOnReturn(rule),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.white_on_return))
        }
        SettingItem::WhiteFollowSpeed => {
            let rows = WhiteFollowSpeed::ALL
                .into_iter()
                .map(|speed| {
                    option_row(
                        labels::follow_speed_name(values, speed),
                        settings.white.follow_speed == speed,
                        SettingChange::WhiteFollowSpeed(speed),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.white_follow_speed))
        }
        SettingItem::WhiteButtonSide => {
            let rows = [ThumbSide::Left, ThumbSide::Right]
                .into_iter()
                .map(|side| {
                    option_row(
                        labels::side_name(values, side),
                        settings.white.button_side == side,
                        SettingChange::WhiteButtonSide(side),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.white_button_side))
        }
        SettingItem::LensShading => {
            let options = std::iter::once(LensShadingSetting::Off).chain(
                [
                    ShadingStrength::Quarter,
                    ShadingStrength::Half,
                    ShadingStrength::ThreeQuarters,
                    ShadingStrength::Full,
                ]
                .map(LensShadingSetting::On),
            );
            let rows = options
                .map(|shading| {
                    option_row(
                        labels::shading_name(values, shading),
                        settings.advanced.lens_shading == shading,
                        SettingChange::LensShading(shading),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.lens_shading))
        }
        SettingItem::Metering => {
            let rows = [MeteringOwner::Ours, MeteringOwner::Phone]
                .into_iter()
                .map(|owner| {
                    option_row(
                        labels::metering_name(values, owner),
                        settings.advanced.metering == owner,
                        SettingChange::Metering(owner),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.metering))
        }
        SettingItem::MediaFolder => {
            let rows = [
                MediaFolder::DcimCamera,
                MediaFolder::DcimFasticamera,
                MediaFolder::PicturesFasticamera,
            ]
            .into_iter()
            .map(|folder| {
                option_row(
                    labels::folder_name(folder),
                    settings.advanced.media_folder == folder,
                    SettingChange::MediaFolder(folder),
                )
            })
            .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.media_folder))
        }
        SettingItem::SeriesLength => {
            let rows = SeriesLength::ALL
                .into_iter()
                .map(|length| {
                    option_row(
                        labels::series_length_name(values, length),
                        settings.recorder.series_length == length,
                        SettingChange::SeriesLength(length),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.series_length))
        }
        SettingItem::DenoisePolicy => {
            let rows = [DenoisePolicySetting::Auto, DenoisePolicySetting::Manual]
                .into_iter()
                .map(|policy| {
                    option_row(
                        labels::denoise_policy_name(values, policy),
                        settings.denoise.policy == policy,
                        SettingChange::DenoisePolicy(policy),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.denoise_policy))
        }
        SettingItem::DenoiseAutoPreset => {
            let rows = [
                AutoDenoisePresetSetting::Balanced,
                AutoDenoisePresetSetting::Quality,
                AutoDenoisePresetSetting::Eco,
            ]
            .into_iter()
            .map(|preset| {
                option_row(
                    labels::denoise_auto_preset_name(values, preset),
                    settings.denoise.auto_preset == preset,
                    SettingChange::DenoiseAutoPreset(preset),
                )
            })
            .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.denoise_auto_preset))
        }
        SettingItem::DenoisePreviewMode => {
            let rows = DenoiseModeSetting::ALL
                .into_iter()
                .map(|mode| {
                    option_row(
                        labels::denoise_mode_name(values, mode),
                        settings.denoise.preview_mode == mode,
                        SettingChange::DenoisePreviewMode(mode),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.denoise_preview_mode))
        }
        SettingItem::DenoisePhotoMode => {
            let rows = DenoiseModeSetting::ALL
                .into_iter()
                .map(|mode| {
                    option_row(
                        labels::denoise_mode_name(values, mode),
                        settings.denoise.photo_mode == mode,
                        SettingChange::DenoisePhotoMode(mode),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.denoise_photo_mode))
        }
        SettingItem::DenoiseStrength => {
            let rows = DenoiseStrengthSetting::ALL
                .into_iter()
                .map(|strength| {
                    option_row(
                        labels::denoise_strength_name(values, strength),
                        settings.denoise.strength == strength,
                        SettingChange::DenoiseStrength(strength),
                    )
                })
                .collect();
            single_group(rows, footnote_of(inputs, item, &footnotes.denoise_strength))
        }
        SettingItem::DebugSummaryGrid => super::debug::summary_grid_groups(inputs),
        SettingItem::MeteringPeriod => super::metering_rate::choice_groups(inputs),
        SettingItem::TimerSlots => timer_groups(inputs, settings),
        SettingItem::StartupPreset => startup_preset_groups(inputs, settings),
        // У переключателей и пунктов шторки подстраницы нет (`SettingsPage::exists` не пускает сюда).
        SettingItem::MirrorFront
        | SettingItem::PreserveAspect
        | SettingItem::PreserveRaw
        | SettingItem::PreserveExposure
        | SettingItem::Grid
        | SettingItem::Level
        | SettingItem::Haptics
        | SettingItem::FlightRecorder
        | SettingItem::DebugAllLayers
        | SettingItem::DebugLayer
        | SettingItem::DebugWarpGrid
        | SettingItem::DenoiseHotPixels
        | SettingItem::DenoiseTemporal
        | SettingItem::DenoiseImageAlignment
        | SettingItem::DenoiseSpatial
        // Страницы видео-настроек и видео-тумблеров Preserve добавятся в сессии video 11.
        | SettingItem::PreserveVideoFormat
        | SettingItem::PreserveVideoColor
        | SettingItem::PreserveVideoStabilization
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
        | SettingItem::VideoMotionShutterCap
        | SettingItem::VideoAutoLowLightFps
        | SettingItem::VideoTorch
        | SettingItem::VideoRecordSound => Vec::new(),
    }
}

/// Строки качества: варианты из конфига; текущее значение, которого в списке нет, добавляется на своё место.
fn quality_rows(
    configured: &[EncoderQuality],
    current: EncoderQuality,
    change_of: fn(EncoderQuality) -> SettingChange,
) -> Vec<RowContent> {
    let mut options = configured.to_vec();
    if !options.contains(&current) {
        options.push(current);
    }
    options.sort_by_key(|quality| quality.value());
    options
        .into_iter()
        .map(|quality| option_row(quality.value().to_string(), quality == current, change_of(quality)))
        .collect()
}

/// Слот таймера, который правит группа.
#[derive(Clone, Copy)]
enum Slot {
    Short,
    Medium,
    Long,
}

/// Подстраница слотов: три группы, в каждой — только секунды, не ломающие порядок «короткий < средний < длинный»
/// при двух других слотах как есть. Заблокированных строк нет: недопустимого значения не видно вообще.
fn timer_groups(inputs: &PageInputs<'_>, settings: &AppSettings) -> Vec<GroupContent> {
    let captions = &inputs.config.text.groups;
    let slots = settings.timer;
    let (short, medium, long) = (
        slots.short().seconds(),
        slots.medium().seconds(),
        slots.long().seconds(),
    );
    let mut groups = Vec::new();
    for (slot, caption, current) in [
        (Slot::Short, &captions.timer_short, short),
        (Slot::Medium, &captions.timer_medium, medium),
        (Slot::Long, &captions.timer_long, long),
    ] {
        let allowed = |seconds: u8| match slot {
            Slot::Short => seconds < medium,
            Slot::Medium => seconds > short && seconds < long,
            Slot::Long => seconds > medium,
        };
        let rows = ALLOWED_TIMER_SECONDS
            .into_iter()
            .filter(|seconds| allowed(*seconds))
            .filter_map(|seconds| {
                let value = TimerSeconds::try_from(seconds).ok()?;
                let draft = match slot {
                    Slot::Short => TimerSlotsDraft {
                        short: value,
                        medium: slots.medium(),
                        long: slots.long(),
                    },
                    Slot::Medium => TimerSlotsDraft {
                        short: slots.short(),
                        medium: value,
                        long: slots.long(),
                    },
                    Slot::Long => TimerSlotsDraft {
                        short: slots.short(),
                        medium: slots.medium(),
                        long: value,
                    },
                };
                Some(option_row(
                    format!("{seconds} {}", inputs.config.text.values.seconds_unit),
                    seconds == current,
                    SettingChange::TimerSlots(draft),
                ))
            })
            .collect();
        groups.push(GroupContent {
            caption: Some(caption.clone()),
            rows,
            footnote: None,
        });
    }
    if let Some(last) = groups.last_mut() {
        last.footnote = Some(footnote_of(
            inputs,
            SettingItem::TimerSlots,
            &inputs.config.text.footnotes.timer_slots,
        ));
    }
    groups
}

/// Подстраница пресета запуска: «Last used», встроенные и свои пресеты из фактов о виде.
fn startup_preset_groups(inputs: &PageInputs<'_>, settings: &AppSettings) -> Vec<GroupContent> {
    let text = &inputs.config.text;
    let current = settings.look.startup;
    let mut groups = vec![GroupContent {
        caption: None,
        rows: vec![option_row(
            text.values.preset_last_used.clone(),
            current == StartupPreset::LastUsed,
            SettingChange::StartupPreset(StartupPreset::LastUsed),
        )],
        footnote: None,
    }];
    let mut builtin_rows = Vec::new();
    let mut user_rows = Vec::new();
    for entry in inputs.presets {
        match entry.id {
            look_contract::PresetId::Builtin(preset) => {
                let startup = StartupPreset::Builtin(labels::builtin_look_of(preset));
                builtin_rows.push(option_row(
                    entry.name.as_str(),
                    current == startup,
                    SettingChange::StartupPreset(startup),
                ));
            }
            look_contract::PresetId::User(id) => {
                let startup = StartupPreset::User(UserPresetKey(id.0));
                user_rows.push(option_row(
                    entry.name.as_str(),
                    current == startup,
                    SettingChange::StartupPreset(startup),
                ));
            }
        }
    }
    // Фактов о виде ещё нет: встроенные пресеты всё равно выбираемы, их имена — из конфига.
    if inputs.presets.is_empty() {
        for look in [
            settings_contract::BuiltinLook::Honest,
            settings_contract::BuiltinLook::AsEye,
        ] {
            let startup = StartupPreset::Builtin(look);
            builtin_rows.push(option_row(
                labels::builtin_look_name(&text.values, look),
                current == startup,
                SettingChange::StartupPreset(startup),
            ));
        }
    }
    let user_is_empty = user_rows.is_empty();
    for (caption, rows) in [
        (&text.groups.preset_builtin, builtin_rows),
        (&text.groups.preset_user, user_rows),
    ] {
        if !rows.is_empty() {
            groups.push(GroupContent {
                caption: Some(caption.clone()),
                rows,
                footnote: None,
            });
        }
    }
    // Пресет запуска, которого уже нет (удалён): показываем его отдельной отмеченной строкой, а не молчим.
    if let StartupPreset::User(key) = current
        && user_is_empty
        && !inputs.presets.is_empty()
    {
        groups.push(GroupContent {
            caption: Some(text.groups.preset_user.clone()),
            rows: vec![option_row(
                text.values.preset_missing.clone(),
                true,
                SettingChange::StartupPreset(StartupPreset::User(key)),
            )],
            footnote: None,
        });
    }
    if let Some(last) = groups.last_mut() {
        last.footnote = Some(footnote_of(
            inputs,
            SettingItem::StartupPreset,
            &text.footnotes.startup_preset,
        ));
    }
    groups
}
