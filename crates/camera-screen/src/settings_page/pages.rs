//! Сборка главной страницы и страницы «Advanced»: группы, строки, пояснения по моменту вступления в силу.

use settings_contract::{
    AppSettings, ApplyMoment, FrontMirror, Haptics, ImageAlignmentSetting, LowLightPrioritySetting, PersistenceState,
    Preserve, SettingItem, SettingsWarning,
};
use ui_kit::list::{CheckState, RowAccessory, SwitchState};

use super::config::{HeifQualityRow, RecorderRows, SettingsPageConfig};
use super::content::{GroupContent, RowContent, RowIntent, ToggleTarget};
use super::labels;
use super::text::SettingsPageText;
use crate::settings_view::SettingsPage;

/// Что нужно сборщику страниц от владельца настроек и от фактов о виде.
pub struct PageInputs<'a> {
    pub settings: &'a AppSettings,
    pub persistence: &'a PersistenceState,
    pub warnings: &'a [SettingsWarning],
    pub presets: &'a [look_contract::PresetEntry],
    pub video_facts: &'a crate::video::VideoFacts,
    /// Итог последнего выбора папки/USB OTG, о котором надо сказать на подстранице места сохранения.
    pub saf_notice: Option<super::SafNotice>,
    /// Итог последнего ввода числа с клавиатуры, о котором надо сказать под строкой ползунка.
    pub numeric_notice: Option<super::NumericNotice>,
    pub config: &'a SettingsPageConfig,
}

/// Подсказка по моменту вступления в силу: под группой, все пункты которой действуют одинаково (не «сразу»).
pub(super) fn apply_moment_footnote(text: &SettingsPageText, items: &[SettingItem]) -> Option<String> {
    let moment = items.first()?.apply_moment();
    if !items.iter().all(|item| item.apply_moment() == moment) {
        return None;
    }
    match moment {
        ApplyMoment::Immediately => None,
        ApplyMoment::NextShot => Some(text.footnotes.next_shot.clone()),
        ApplyMoment::NextRecording => Some(text.footnotes.next_recording.clone()),
        ApplyMoment::NextLaunch => Some(text.footnotes.next_launch.clone()),
    }
}

fn switch_state(on: bool) -> SwitchState {
    if on { SwitchState::On } else { SwitchState::Off }
}

fn drill_row(label: &str, value: String, page: SettingsPage) -> RowContent {
    RowContent {
        label: label.to_owned(),
        value: Some(value),
        accessory: RowAccessory::Chevron,
        intent: RowIntent::Open(page),
    }
}

pub(super) fn choice_row(item: SettingItem, label: &str, value: String) -> RowContent {
    drill_row(label, value, SettingsPage::Choice(item))
}

pub(super) fn switch_row(label: &str, on: bool, target: ToggleTarget) -> RowContent {
    RowContent {
        label: label.to_owned(),
        value: None,
        accessory: RowAccessory::Switch(switch_state(on)),
        intent: RowIntent::Toggle(target),
    }
}

pub(super) fn group(caption: &str, rows: Vec<RowContent>, footnote: Option<String>) -> GroupContent {
    GroupContent {
        caption: Some(caption.to_owned()),
        rows,
        footnote,
    }
}

/// Группы предупреждений: по группе на предупреждение (строка-заголовок и пояснение под ней); подпись «Notice» — у первой.
pub(super) fn notice_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let notices = &inputs.config.text.notices;
    let mut picked = Vec::new();
    match inputs.persistence {
        PersistenceState::Saved => {}
        PersistenceState::SavesRefused(_) => picked.push(&notices.saves_refused),
        PersistenceState::InMemoryOnly => picked.push(&notices.in_memory_only),
    }
    for warning in inputs.warnings {
        picked.push(match warning {
            SettingsWarning::CorruptFileSetAside { .. } => &notices.corrupt_file_set_aside,
            SettingsWarning::NewerSchemaKeptUntouched { .. } => &notices.newer_schema_kept_untouched,
            SettingsWarning::SaveFailed { .. } => &notices.save_failed,
            SettingsWarning::LegacyWhiteImported { .. } => &notices.legacy_white_imported,
        });
    }
    picked
        .into_iter()
        .enumerate()
        .map(|(index, notice)| GroupContent {
            caption: (index == 0).then(|| inputs.config.text.groups.notice.clone()),
            rows: vec![RowContent {
                label: notice.headline.clone(),
                value: None,
                accessory: RowAccessory::None,
                intent: RowIntent::Inert,
            }],
            footnote: Some(notice.detail.clone()),
        })
        .collect()
}

/// Группа «Photo»: формат, качество HEIF (если строка не скрыта конфигом), зеркало фронта.
///
/// Сноска о моменте вступления в силу считается только по показанным пунктам: скрытая строка не должна
/// влиять на подсказку под группой.
fn photo_group(inputs: &PageInputs<'_>) -> GroupContent {
    let text = &inputs.config.text;
    let settings = inputs.settings;
    let items = &text.items;
    // Пары «пункт словаря → строка» в порядке показа; из них же берётся список для сноски.
    let mut shown: Vec<(SettingItem, RowContent)> = vec![
        (
            SettingItem::PhotoFormat,
            choice_row(
                SettingItem::PhotoFormat,
                &items.photo_format,
                labels::format_name(&text.values, settings.photo.format).to_owned(),
            ),
        ),
        (
            SettingItem::DngMode,
            choice_row(
                SettingItem::DngMode,
                &items.dng_mode,
                labels::dng_mode_name(&text.values, settings.photo.dng_mode).to_owned(),
            ),
        ),
    ];
    if inputs.config.heif_quality_row == HeifQualityRow::Shown {
        shown.push((
            SettingItem::HeifQuality,
            choice_row(
                SettingItem::HeifQuality,
                &items.heif_quality,
                settings.photo.heif_quality.value().to_string(),
            ),
        ));
    }
    shown.push((
        SettingItem::MirrorFront,
        switch_row(
            &items.mirror_front,
            settings.photo.mirror_front == FrontMirror::LikePreview,
            ToggleTarget::MirrorFront,
        ),
    ));
    let shown_items: Vec<SettingItem> = shown.iter().map(|(item, _)| *item).collect();
    let rows = shown.into_iter().map(|(_, row)| row).collect();
    group(&text.groups.photo, rows, apply_moment_footnote(text, &shown_items))
}

/// Группа «Recorder» (только когда конфиг её показывает): длина серии RAW.
fn recorder_group(inputs: &PageInputs<'_>) -> GroupContent {
    let text = &inputs.config.text;
    group(
        &text.groups.recorder,
        vec![choice_row(
            SettingItem::SeriesLength,
            &text.items.series_length,
            labels::series_length_name(&text.values, inputs.settings.recorder.series_length).to_owned(),
        )],
        apply_moment_footnote(text, &[SettingItem::SeriesLength]),
    )
}

/// Главная страница.
pub(super) fn main_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let text = &inputs.config.text;
    let settings = inputs.settings;
    let values = &text.values;
    let items = &text.items;
    let mut groups = notice_groups(inputs);

    groups.push(photo_group(inputs));
    // Вход в раздел «Video»: отдельная группа без подписи сразу под «Photo» («Video ›»).
    groups.push(GroupContent {
        caption: None,
        rows: vec![RowContent {
            label: text.video.page_title.clone(),
            value: None,
            accessory: RowAccessory::Chevron,
            intent: RowIntent::Open(SettingsPage::Video),
        }],
        footnote: None,
    });
    let mut exposure_rows = vec![
        choice_row(
            SettingItem::Flicker,
            &items.flicker,
            labels::flicker_name(values, settings.exposure.flicker).to_owned(),
        ),
        choice_row(
            SettingItem::EvStep,
            &items.ev_step,
            labels::ev_step_name(values, settings.exposure.ev_step).to_owned(),
        ),
        choice_row(
            SettingItem::EvRange,
            &items.ev_range,
            labels::ev_range_name(values, settings.exposure.ev_range).to_owned(),
        ),
        choice_row(
            SettingItem::LowLightPriority,
            &items.low_light_priority,
            labels::low_light_priority_name(values, settings.exposure.low_light_priority).to_owned(),
        ),
    ];
    if settings.exposure.low_light_priority == LowLightPrioritySetting::FrameRateFirst {
        exposure_rows.push(choice_row(
            SettingItem::LowLightIsoThreshold,
            &items.low_light_iso_threshold,
            labels::low_light_iso_threshold_name(values, settings.exposure.low_light_iso_threshold).to_owned(),
        ));
    }
    exposure_rows.push(choice_row(
        SettingItem::LowLightMaxShutter,
        &items.low_light_max_shutter,
        labels::low_light_max_shutter_name(values, settings.exposure.low_light_max_shutter).to_owned(),
    ));
    groups.push(group(&text.groups.exposure, exposure_rows, None));
    groups.push(group(
        &text.groups.white,
        vec![
            choice_row(
                SettingItem::WhiteOnReturn,
                &items.white_on_return,
                labels::on_return_name(values, settings.white.on_return).to_owned(),
            ),
            choice_row(
                SettingItem::WhiteFollowSpeed,
                &items.white_follow_speed,
                labels::follow_speed_name(values, settings.white.follow_speed).to_owned(),
            ),
            choice_row(
                SettingItem::WhiteButtonSide,
                &items.white_button_side,
                labels::side_name(values, settings.white.button_side).to_owned(),
            ),
        ],
        None,
    ));
    groups.push(group(
        &text.groups.look,
        vec![choice_row(
            SettingItem::StartupPreset,
            &items.startup_preset,
            labels::startup_preset_name(text, settings.look.startup, inputs.presets),
        )],
        apply_moment_footnote(text, &[SettingItem::StartupPreset]),
    ));
    groups.push(group(
        &text.groups.timer,
        vec![choice_row(
            SettingItem::TimerSlots,
            &items.timer_slots,
            labels::timer_summary(text, settings),
        )],
        None,
    ));
    groups.push(group(
        &text.groups.preserve,
        vec![
            switch_row(
                &items.preserve_aspect,
                settings.preserve.aspect == Preserve::Keep,
                ToggleTarget::PreserveAspect,
            ),
            switch_row(
                &items.preserve_raw,
                settings.preserve.raw == Preserve::Keep,
                ToggleTarget::PreserveRaw,
            ),
            switch_row(
                &items.preserve_exposure,
                settings.preserve.exposure == Preserve::Keep,
                ToggleTarget::PreserveExposure,
            ),
        ],
        Some(text.footnotes.preserve.clone()),
    ));
    groups.push(group(
        &text.groups.feedback,
        vec![switch_row(
            &items.haptics,
            settings.feedback.haptics == Haptics::On,
            ToggleTarget::Haptics,
        )],
        None,
    ));
    // Вход в раздел «Denoise»: отдельная группа без подписи («Denoise ›») до Advanced.
    groups.push(GroupContent {
        caption: None,
        rows: vec![RowContent {
            label: text.denoise_title.clone(),
            value: None,
            accessory: RowAccessory::Chevron,
            intent: RowIntent::Open(SettingsPage::Denoise),
        }],
        footnote: None,
    });
    if inputs.config.recorder_rows == RecorderRows::Shown {
        groups.push(recorder_group(inputs));
    }
    // Вход на «Advanced»: отдельная группа без подписи, только «название ›».
    groups.push(GroupContent {
        caption: None,
        rows: vec![RowContent {
            label: text.advanced_title.clone(),
            value: None,
            accessory: RowAccessory::Chevron,
            intent: RowIntent::Open(SettingsPage::Advanced),
        }],
        footnote: None,
    });
    // «Debug» — всегда последняя строка главной страницы (FR16).
    groups.push(super::debug::entry_group(text));
    groups
}

/// Страница «Denoise» (`DN121`): Policy (`Auto`/`Manual`), пресет в `Auto`, раздельные режимы превью и фото,
/// и либо условный `Image alignment` (`Auto`), либо 4 независимых тумблера слоёв (`Manual`).
pub(super) fn denoise_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    use settings_contract::{DenoiseLayerToggle, DenoisePolicySetting};

    let text = &inputs.config.text;
    let denoise = inputs.settings.denoise;
    let values = &text.values;
    let items = &text.items;

    let mut policy_rows = vec![choice_row(
        SettingItem::DenoisePolicy,
        &items.denoise_policy,
        labels::denoise_policy_name(values, denoise.policy).to_owned(),
    )];
    if denoise.policy == DenoisePolicySetting::Auto {
        policy_rows.push(choice_row(
            SettingItem::DenoiseAutoPreset,
            &items.denoise_auto_preset,
            labels::denoise_auto_preset_name(values, denoise.auto_preset).to_owned(),
        ));
    }

    let mut mode_rows = vec![
        choice_row(
            SettingItem::DenoisePreviewMode,
            &items.denoise_preview_mode,
            labels::denoise_mode_name(values, denoise.preview_mode).to_owned(),
        ),
        choice_row(
            SettingItem::DenoisePhotoMode,
            &items.denoise_photo_mode,
            labels::denoise_mode_name(values, denoise.photo_mode).to_owned(),
        ),
    ];
    if denoise.is_strength_relevant() {
        mode_rows.push(choice_row(
            SettingItem::DenoiseStrength,
            &items.denoise_strength,
            labels::denoise_strength_name(values, denoise.strength).to_owned(),
        ));
    }

    let mut groups = vec![
        group(&text.groups.denoise, policy_rows, None),
        GroupContent {
            caption: None,
            rows: mode_rows,
            footnote: None,
        },
    ];

    match denoise.policy {
        DenoisePolicySetting::Auto => {
            if denoise.any_mode_enabled() {
                groups.push(GroupContent {
                    caption: None,
                    rows: vec![switch_row(
                        &items.denoise_image_alignment,
                        denoise.image_alignment == ImageAlignmentSetting::On,
                        ToggleTarget::DenoiseImageAlignment,
                    )],
                    footnote: None,
                });
            }
        }
        DenoisePolicySetting::Manual => {
            groups.push(group(
                &text.groups.denoise_layers,
                vec![
                    switch_row(
                        &items.denoise_hot_pixels,
                        denoise.hot_pixels == DenoiseLayerToggle::On,
                        ToggleTarget::DenoiseHotPixels,
                    ),
                    switch_row(
                        &items.denoise_temporal,
                        denoise.temporal == DenoiseLayerToggle::On,
                        ToggleTarget::DenoiseTemporal,
                    ),
                    switch_row(
                        &items.denoise_image_alignment,
                        denoise.image_alignment == ImageAlignmentSetting::On,
                        ToggleTarget::DenoiseImageAlignment,
                    ),
                    switch_row(
                        &items.denoise_spatial,
                        denoise.spatial == DenoiseLayerToggle::On,
                        ToggleTarget::DenoiseSpatial,
                    ),
                ],
                None,
            ));
        }
    }
    groups
}

/// Страница «Advanced»: качество JPEG, виньетирование, экспонометрия и её частота, папка.
pub(super) fn advanced_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let text = &inputs.config.text;
    let advanced = &inputs.settings.advanced;
    let values = &text.values;
    let items = &text.items;
    let mut groups = vec![
        group(
            &text.groups.advanced_image,
            vec![
                choice_row(
                    SettingItem::JpegQuality,
                    &items.jpeg_quality,
                    advanced.jpeg_quality.value().to_string(),
                ),
                choice_row(
                    SettingItem::LensShading,
                    &items.lens_shading,
                    labels::shading_name(values, advanced.lens_shading).to_owned(),
                ),
            ],
            None,
        ),
        group(
            &text.groups.advanced_metering,
            vec![choice_row(
                SettingItem::Metering,
                &items.metering,
                labels::metering_name(values, advanced.metering).to_owned(),
            )],
            apply_moment_footnote(text, &[SettingItem::Metering]),
        ),
        group(
            &text.groups.advanced_storage,
            vec![choice_row(
                SettingItem::MediaFolder,
                &items.media_folder,
                labels::folder_name(advanced.media_folder).to_owned(),
            )],
            apply_moment_footnote(text, &[SettingItem::MediaFolder]),
        ),
    ];
    // Частота замера действует сразу, поэтому не в группе владельца замера (там подсказка «при следующем запуске»);
    // видна только при нашем замере. Стоит сразу после группы «Metering», перед хранилищем.
    if let Some(rate) = super::metering_rate::advanced_group(inputs) {
        groups.insert(2, rate);
    }
    groups
}

/// Подсвеченная галочка строки выбора.
pub(super) fn check_of(selected: bool) -> RowAccessory {
    RowAccessory::Check(if selected {
        CheckState::Checked
    } else {
        CheckState::Unchecked
    })
}
