//! Правка настроек по путям (`apply_leaf_changes`): так прогон на ПК играет `settings_change` и правки агента.

use serde_json::json;

use super::fast_config;
use crate::test_support::TempDir;
use crate::{LeafChangeOutcome, LegacyWhiteSource, SettingsDrift, SettingsLeafChange, SettingsStore};

fn leaf(path: &str, value: serde_json::Value) -> SettingsLeafChange {
    SettingsLeafChange {
        path: path.to_owned(),
        value,
    }
}

#[test]
fn leaves_apply_all_together_or_not_at_all() {
    let dir = TempDir::new("leaf-changes");
    let store = SettingsStore::open(dir.path(), &fast_config(), LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store;
    let before = store.snapshot();
    let period = leaf("advanced.metering_period", json!(9));

    let outcome = store
        .apply_leaf_changes(&[period.clone(), leaf("advanced.no_such_setting", json!(1))])
        .expect("настройки переводятся в JSON");
    assert!(
        matches!(&outcome, LeafChangeOutcome::Rejected(drift)
            if matches!(drift.as_slice(), [SettingsDrift::UnknownSkipped { path }] if path == "advanced.no_such_setting")),
        "{outcome:?}"
    );
    assert_eq!(
        store.snapshot().settings,
        before.settings,
        "годный лист из отвергнутой пачки не применён"
    );
    assert_eq!(store.snapshot().generation, before.generation);

    let outcome = store
        .apply_leaf_changes(std::slice::from_ref(&period))
        .expect("настройки переводятся в JSON");
    assert!(matches!(outcome, LeafChangeOutcome::Applied(_)), "{outcome:?}");
    assert_eq!(store.snapshot().settings.advanced.metering_period.every_n_frames(), 9);
    assert!(store.snapshot().generation > before.generation);

    let outcome = store
        .apply_leaf_changes(&[period])
        .expect("настройки переводятся в JSON");
    assert!(matches!(outcome, LeafChangeOutcome::AlreadyInState), "{outcome:?}");
}
