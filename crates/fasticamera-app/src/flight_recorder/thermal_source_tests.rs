//! Уровень нагрева для заголовка: источник читает владельца (`ThermalPolicy`), а не копию, и не выдумывает уровень.

use std::sync::Arc;

use frame_journal::record::ThermalLevel;
use shell_contract::thermal::{ThermalHeadroom, ThermalReading, ThermalStatus};
use shell_contract::thermal_policy::{ThermalPolicy, ThermalPolicyConfig};

use super::ThermalSource;

fn policy() -> Arc<ThermalPolicy> {
    Arc::new(ThermalPolicy::new(ThermalPolicyConfig::default()).expect("конфиг по умолчанию верен"))
}

fn observe(policy: &ThermalPolicy, status: ThermalStatus) {
    policy.observe(ThermalReading {
        status,
        headroom: ThermalHeadroom::Unavailable,
    });
}

#[test]
fn unknown_until_a_policy_is_attached_and_has_seen_a_reading() {
    let source = ThermalSource::default();
    assert_eq!(source.level_now(), None, "политика не подключена");

    let policy = policy();
    assert!(source.attach(Arc::clone(&policy)));
    assert_eq!(
        source.level_now(),
        None,
        "показаний ещё не было: уровень не выдумывается"
    );
}

#[test]
fn follows_the_latest_reading_of_the_owner_without_keeping_a_copy() {
    let source = ThermalSource::default();
    let policy = policy();
    assert!(source.attach(Arc::clone(&policy)));

    observe(&policy, ThermalStatus::Moderate);
    assert_eq!(source.level_now(), Some(ThermalLevel::Moderate));
    observe(&policy, ThermalStatus::Severe);
    assert_eq!(
        source.level_now(),
        Some(ThermalLevel::Severe),
        "новое показание владельца видно сразу"
    );
}

#[test]
fn clones_share_the_attachment_and_the_policy_is_attached_only_once() {
    let source = ThermalSource::default();
    let clone = source.clone();
    let first = policy();
    let second = policy();
    assert!(source.attach(Arc::clone(&first)));
    assert!(!clone.attach(Arc::clone(&second)), "второе подключение отвергнуто");

    observe(&first, ThermalStatus::Light);
    observe(&second, ThermalStatus::Critical);
    assert_eq!(
        clone.level_now(),
        Some(ThermalLevel::Light),
        "клон читает ту же, первую политику"
    );
}
