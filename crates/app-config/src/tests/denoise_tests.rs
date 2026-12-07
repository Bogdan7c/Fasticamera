//! Тесты обратной совместимости и сохранения настроек шумодава (`10a`, `10c`).

use settings_contract::{
    AutoDenoisePresetSetting, DenoiseLayerToggle, DenoiseModeSetting, DenoisePolicySetting, DenoiseStrengthSetting,
    ImageAlignmentSetting, PhotoFormat, SettingChange,
};

use super::*;

#[test]
fn denoise_settings_roundtrip_and_legacy_v1_without_denoise_defaults_cleanly() {
    let dir = TempDir::new("denoise-legacy");
    // Старый settings.json схемы v1 без поля `denoise` внутри `settings`.
    let legacy = json!({
        "schema_version": 1,
        "settings": {
            "photo": { "format": "jpeg" }
        },
        "imported": { "legacy_white": true }
    });
    fs::write(dir.path().join(FILE_NAME), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(1) });
    let snap = opened.store.snapshot();
    assert_eq!(snap.settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(snap.settings.denoise.policy, DenoisePolicySetting::Auto);
    assert_eq!(snap.settings.denoise.auto_preset, AutoDenoisePresetSetting::Balanced);
    assert_eq!(snap.settings.denoise.preview_mode, DenoiseModeSetting::ChromaOnly3x3);
    assert_eq!(snap.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral3x3);
    assert_eq!(snap.settings.denoise.strength, DenoiseStrengthSetting::Standard);
    assert_eq!(snap.settings.denoise.image_alignment, ImageAlignmentSetting::On);
    assert_eq!(snap.settings.denoise.hot_pixels, DenoiseLayerToggle::On);
    assert_eq!(snap.settings.denoise.temporal, DenoiseLayerToggle::On);
    assert_eq!(snap.settings.denoise.spatial, DenoiseLayerToggle::On);

    let snap2 = applied(
        opened
            .store
            .apply(SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly5x5)),
    );
    assert_eq!(snap2.settings.denoise.preview_mode, DenoiseModeSetting::ChromaOnly5x5);
    let snap2b = applied(
        opened
            .store
            .apply(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral5x5)),
    );
    assert_eq!(snap2b.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral5x5);
    let snap3 = applied(
        opened
            .store
            .apply(SettingChange::DenoiseImageAlignment(ImageAlignmentSetting::Off)),
    );
    assert_eq!(snap3.settings.denoise.image_alignment, ImageAlignmentSetting::Off);
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoisePolicy(DenoisePolicySetting::Manual)),
    );
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoiseAutoPreset(AutoDenoisePresetSetting::Eco)),
    );
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoiseHotPixels(DenoiseLayerToggle::Off)),
    );
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoiseTemporal(DenoiseLayerToggle::Off)),
    );
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoiseSpatial(DenoiseLayerToggle::Off)),
    );
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoiseStrength(DenoiseStrengthSetting::Strong)),
    );
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);

    let reopened = open(dir.path());
    let snap4 = reopened.store.snapshot();
    assert_eq!(snap4.settings.denoise.policy, DenoisePolicySetting::Manual);
    assert_eq!(snap4.settings.denoise.auto_preset, AutoDenoisePresetSetting::Eco);
    assert_eq!(snap4.settings.denoise.preview_mode, DenoiseModeSetting::ChromaOnly5x5);
    assert_eq!(snap4.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral5x5);
    assert_eq!(snap4.settings.denoise.strength, DenoiseStrengthSetting::Strong);
    assert_eq!(snap4.settings.denoise.image_alignment, ImageAlignmentSetting::Off);
    assert_eq!(snap4.settings.denoise.hot_pixels, DenoiseLayerToggle::Off);
    assert_eq!(snap4.settings.denoise.temporal, DenoiseLayerToggle::Off);
    assert_eq!(snap4.settings.denoise.spatial, DenoiseLayerToggle::Off);
}

#[test]
fn denoise_strength_legacy_migration_and_corrupt_quarantine() {
    // Старый файл v1 с секцией denoise без поля `strength` должен мигрировать в `Standard`, не теряя остальных полей.
    let dir = TempDir::new("denoise-strength-legacy");
    let legacy_without_strength = json!({
        "schema_version": 1,
        "settings": {
            "denoise": {
                "policy": "manual",
                "preview_mode": "bilateral_3x3",
                "photo_mode": "bilateral_5x5",
                "image_alignment": "off"
            }
        }
    });
    fs::write(
        dir.path().join(FILE_NAME),
        serde_json::to_vec_pretty(&legacy_without_strength).unwrap(),
    )
    .unwrap();
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(1) });
    let snap = opened.store.snapshot();
    assert_eq!(snap.settings.denoise.policy, DenoisePolicySetting::Manual);
    assert_eq!(snap.settings.denoise.preview_mode, DenoiseModeSetting::Bilateral3x3);
    assert_eq!(snap.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral5x5);
    assert_eq!(snap.settings.denoise.image_alignment, ImageAlignmentSetting::Off);
    assert_eq!(snap.settings.denoise.strength, DenoiseStrengthSetting::Standard);

    // Light переживает перезапуск.
    let _ = applied(
        opened
            .store
            .apply(SettingChange::DenoiseStrength(DenoiseStrengthSetting::Light)),
    );
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.denoise.strength,
        DenoiseStrengthSetting::Light
    );

    // Невалидное значение strength отправляет файл в карантин и откатывает настройки к умолчаниям.
    let bad_dir = TempDir::new("denoise-strength-corrupt");
    let corrupt_json = br#"{"schema_version":1,"settings":{"denoise":{"strength":"ultra_mega"}}}"#;
    fs::write(bad_dir.path().join(FILE_NAME), corrupt_json).unwrap();
    let bad_opened = open(bad_dir.path());
    assert!(
        matches!(bad_opened.outcome, LoadOutcome::CorruptSetAside { .. }),
        "битый strength должен уходить в карантин: {:?}",
        bad_opened.outcome
    );
    assert_eq!(
        bad_opened.store.snapshot().settings.denoise.strength,
        DenoiseStrengthSetting::Standard
    );
    assert_eq!(files_with(bad_dir.path(), crate::QUARANTINE_FILE_MARKER).len(), 1);
}
