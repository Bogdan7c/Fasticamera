//! Тесты раздела `Settings → Denoise ›` (`DN103`, `DN104`, `DN114`, `DN121`).

use settings_contract::{
    AppSettings, ApplyMoment, AutoDenoisePresetSetting, DenoiseLayerToggle, DenoiseModeSetting, DenoisePolicySetting,
    DenoiseStrengthSetting, ImageAlignmentSetting, SettingChange, SettingItem,
};
use ui_kit::list::{RowAccessory, SwitchState};

use super::content_tests::{checked_labels, row, rows, simple};
use super::{RowIntent, ToggleTarget};
use crate::settings_view::SettingsPage;

#[test]
fn denoise_subsection_separates_preview_and_photo_modes_and_hides_alignment_only_when_both_off() {
    assert!(SettingsPage::Denoise.exists());
    assert!(SettingsPage::Choice(SettingItem::DenoisePreviewMode).exists());
    assert!(SettingsPage::Choice(SettingItem::DenoisePhotoMode).exists());
    assert!(!SettingsPage::Choice(SettingItem::DenoiseImageAlignment).exists());
    assert_eq!(SettingItem::DenoisePreviewMode.apply_moment(), ApplyMoment::Immediately);
    assert_eq!(SettingItem::DenoisePhotoMode.apply_moment(), ApplyMoment::NextShot);

    // По умолчанию (DN114/DN104): Preview = Chroma 3×3, Photo = Bilateral 3×3, Image alignment = On.
    let mut settings = AppSettings::default();
    let page_default = simple(SettingsPage::Denoise, &settings);
    assert_eq!(page_default.title, "Denoise");
    assert_eq!(
        row(&page_default, "Preview & video").value.as_deref(),
        Some("Chroma 3×3")
    );
    assert_eq!(row(&page_default, "Photo").value.as_deref(), Some("Bilateral 3×3"));
    assert_eq!(
        row(&page_default, "Image alignment").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&page_default, "Image alignment").intent,
        RowIntent::Toggle(ToggleTarget::DenoiseImageAlignment)
    );

    // Если выключен только один режим — строка Image alignment остаётся видимой.
    settings.denoise.preview_mode = DenoiseModeSetting::Off;
    settings.denoise.image_alignment = ImageAlignmentSetting::Off;
    let page_photo_only = simple(SettingsPage::Denoise, &settings);
    assert_eq!(row(&page_photo_only, "Preview & video").value.as_deref(), Some("Off"));
    assert_eq!(row(&page_photo_only, "Photo").value.as_deref(), Some("Bilateral 3×3"));
    assert_eq!(
        row(&page_photo_only, "Image alignment").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );

    // Оба Off: строка Image alignment скрыта.
    settings.denoise.photo_mode = DenoiseModeSetting::Off;
    let page_all_off = simple(SettingsPage::Denoise, &settings);
    assert!(
        rows(&page_all_off).iter().all(|r| r.label != "Image alignment"),
        "при обоих выключенных режимах строка Image alignment должна быть скрыта"
    );
    assert!(
        rows(&page_all_off)
            .iter()
            .all(|r| r.label != "Hot pixels" && r.label != "Temporal CR5" && r.label != "Spatial"),
        "в Auto ручные слои не показываются"
    );

    // Подстраница выбора превью/видео: все 5 вариантов.
    let preview_choice = simple(SettingsPage::Choice(SettingItem::DenoisePreviewMode), &settings);
    assert_eq!(
        rows(&preview_choice)
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        ["Off", "Chroma 3×3", "Bilateral 3×3", "Chroma 5×5", "Bilateral 5×5"]
    );
    assert_eq!(checked_labels(&preview_choice), ["Off"]);
    assert_eq!(
        row(&preview_choice, "Chroma 3×3").intent,
        RowIntent::Choose(SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly3x3))
    );
    assert_eq!(
        row(&preview_choice, "Bilateral 5×5").intent,
        RowIntent::Choose(SettingChange::DenoisePreviewMode(DenoiseModeSetting::Bilateral5x5))
    );

    // Подстраница выбора снимка: все 5 вариантов + примечание «Applies from the next shot.».
    let photo_choice = simple(SettingsPage::Choice(SettingItem::DenoisePhotoMode), &settings);
    assert_eq!(
        rows(&photo_choice).iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
        ["Off", "Chroma 3×3", "Bilateral 3×3", "Chroma 5×5", "Bilateral 5×5"]
    );
    assert_eq!(
        row(&photo_choice, "Bilateral 3×3").intent,
        RowIntent::Choose(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral3x3))
    );
    assert!(
        photo_choice.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|text| text.contains("Applies from the next shot.")),
        "фото-режим вступает в силу со следующего снимка"
    );
}

#[test]
fn denoise_subsection_supports_auto_presets_and_manual_four_layer_toggles() {
    // По умолчанию: Policy = Auto, Auto preset = Balanced, 3 группы.
    let mut settings = AppSettings::default();
    let auto_page = simple(SettingsPage::Denoise, &settings);
    assert_eq!(row(&auto_page, "Policy").value.as_deref(), Some("Auto"));
    assert_eq!(row(&auto_page, "Auto preset").value.as_deref(), Some("Balanced"));
    assert!(rows(&auto_page).iter().all(|r| r.label != "Hot pixels"));

    // Подстраница выбора Policy и Auto preset.
    assert!(SettingsPage::Choice(SettingItem::DenoisePolicy).exists());
    assert!(SettingsPage::Choice(SettingItem::DenoiseAutoPreset).exists());
    let policy_choice = simple(SettingsPage::Choice(SettingItem::DenoisePolicy), &settings);
    assert_eq!(
        rows(&policy_choice)
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        ["Auto", "Manual"]
    );
    assert_eq!(
        row(&policy_choice, "Manual").intent,
        RowIntent::Choose(SettingChange::DenoisePolicy(DenoisePolicySetting::Manual))
    );

    let preset_choice = simple(SettingsPage::Choice(SettingItem::DenoiseAutoPreset), &settings);
    assert_eq!(
        rows(&preset_choice)
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        ["Balanced", "Quality", "Eco"]
    );
    assert_eq!(
        row(&preset_choice, "Eco").intent,
        RowIntent::Choose(SettingChange::DenoiseAutoPreset(AutoDenoisePresetSetting::Eco))
    );

    // Переключение на Manual скрывает Auto preset и открывает все 4 тумблера слоёв.
    settings.denoise.policy = DenoisePolicySetting::Manual;
    settings.denoise.hot_pixels = DenoiseLayerToggle::Off;
    settings.denoise.temporal = DenoiseLayerToggle::On;
    settings.denoise.image_alignment = ImageAlignmentSetting::Off;
    settings.denoise.spatial = DenoiseLayerToggle::Off;
    let manual_page = simple(SettingsPage::Denoise, &settings);
    assert_eq!(row(&manual_page, "Policy").value.as_deref(), Some("Manual"));
    assert!(rows(&manual_page).iter().all(|r| r.label != "Auto preset"));
    assert_eq!(
        row(&manual_page, "Hot pixels").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
    assert_eq!(
        row(&manual_page, "Temporal CR5").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&manual_page, "Image alignment").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
    assert_eq!(
        row(&manual_page, "Spatial").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
    assert_eq!(
        ToggleTarget::DenoiseHotPixels.change_for(SwitchState::On),
        SettingChange::DenoiseHotPixels(DenoiseLayerToggle::On)
    );
    assert_eq!(
        ToggleTarget::DenoiseTemporal.change_for(SwitchState::Off),
        SettingChange::DenoiseTemporal(DenoiseLayerToggle::Off)
    );
    assert_eq!(
        ToggleTarget::DenoiseSpatial.change_for(SwitchState::On),
        SettingChange::DenoiseSpatial(DenoiseLayerToggle::On)
    );
}

#[test]
fn denoise_strength_row_visibility_and_choice_subpage() {
    assert!(SettingsPage::Choice(SettingItem::DenoiseStrength).exists());
    assert_eq!(SettingItem::DenoiseStrength.apply_moment(), ApplyMoment::Immediately);

    // По умолчанию (Auto): строка Strength видна со значением Standard.
    let mut settings = AppSettings::default();
    let page_default = simple(SettingsPage::Denoise, &settings);
    assert_eq!(row(&page_default, "Strength").value.as_deref(), Some("Standard"));
    assert_eq!(
        row(&page_default, "Strength").intent,
        RowIntent::Open(SettingsPage::Choice(SettingItem::DenoiseStrength))
    );

    // Подстраница выбора силы.
    settings.denoise.strength = DenoiseStrengthSetting::Strong;
    let choice_page = simple(SettingsPage::Choice(SettingItem::DenoiseStrength), &settings);
    assert_eq!(
        rows(&choice_page).iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
        ["Light", "Standard", "Strong"]
    );
    assert_eq!(checked_labels(&choice_page), ["Strong"]);
    assert_eq!(
        row(&choice_page, "Light").intent,
        RowIntent::Choose(SettingChange::DenoiseStrength(DenoiseStrengthSetting::Light))
    );
    assert!(
        choice_page.groups[0]
            .footnote
            .as_deref()
            .is_some_and(|text| text.contains("preview, video, and photos"))
    );

    // Если оба режима Off — строка Strength скрывается.
    settings.denoise.preview_mode = DenoiseModeSetting::Off;
    settings.denoise.photo_mode = DenoiseModeSetting::Off;
    let page_both_off = simple(SettingsPage::Denoise, &settings);
    assert!(rows(&page_both_off).iter().all(|r| r.label != "Strength"));

    // В Manual при включённом режиме и хотя бы одном вычислительном слое Strength видна;
    // при всех выключенных вычислительных слоях (даже при Image alignment = On) — скрыта.
    settings.denoise.policy = DenoisePolicySetting::Manual;
    settings.denoise.preview_mode = DenoiseModeSetting::ChromaOnly3x3;
    settings.denoise.hot_pixels = DenoiseLayerToggle::Off;
    settings.denoise.temporal = DenoiseLayerToggle::On;
    settings.denoise.spatial = DenoiseLayerToggle::Off;
    let page_manual_active = simple(SettingsPage::Denoise, &settings);
    assert_eq!(row(&page_manual_active, "Strength").value.as_deref(), Some("Strong"));

    settings.denoise.temporal = DenoiseLayerToggle::Off;
    settings.denoise.image_alignment = ImageAlignmentSetting::On;
    let page_manual_all_off = simple(SettingsPage::Denoise, &settings);
    assert!(rows(&page_manual_all_off).iter().all(|r| r.label != "Strength"));
}
