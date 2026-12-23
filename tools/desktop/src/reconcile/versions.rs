//! Версии алгоритмов: часть сцены `versions` (`config-versions.json`) против номеров этой сборки (E138).
//!
//! Имена номеров — поля [`AlgorithmVersions`]. Сцена сборки, писавшей только номер стабилизатора
//! (`stabilizer.algorithm_version`), известна лишь по нему: остальные системы получают пометку «версия неизвестна».

use std::collections::BTreeMap;

use fasticamera::scene_platform::AlgorithmVersions;
use serde_json::Value;

/// Номера версий по именам алгоритмов.
pub(super) type Numbers = BTreeMap<String, u64>;

/// Имя номера стабилизатора: у старых сцен он лежит отдельно от остальных.
const STABILIZER: &str = "stabilizer";

/// Что сказали номера версий.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum VersionCheck {
    /// Сверять нечего или номера совпали.
    Comparable,
    /// У сборки номер есть, у сцены его нет.
    Unknown,
    /// Номера разные: повтор считает другим алгоритмом.
    Mismatch {
        /// Номер сцены.
        scene: u64,
        /// Номер сборки.
        build: u64,
    },
}

fn numbers_of(versions: AlgorithmVersions) -> Result<Numbers, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(versions)?)
}

/// Номера этой сборки.
pub(super) fn of_this_build() -> Result<Numbers, String> {
    numbers_of(AlgorithmVersions::of_this_build()).map_err(|error| format!("номера версий сборки: {error}"))
}

/// Номера из текста части `versions` сцены.
pub(super) fn of_scene(json_text: &str) -> Result<Numbers, String> {
    let failed = |error: serde_json::Error| format!("часть versions сцены не разбирается: {error}");
    if let Some(versions) = AlgorithmVersions::from_versions_document(json_text).map_err(failed)? {
        return numbers_of(versions).map_err(failed);
    }
    let document: Value = serde_json::from_str(json_text).map_err(failed)?;
    Ok(document[STABILIZER]["algorithm_version"]
        .as_u64()
        .map(|number| (STABILIZER.to_owned(), number))
        .into_iter()
        .collect())
}

/// Сверяет номер `key`. Номера у сборки нет — система номера не несёт.
pub(super) fn check(scene: &Numbers, build: &Numbers, key: &str) -> VersionCheck {
    let Some(&build) = build.get(key) else {
        return VersionCheck::Comparable;
    };
    match scene.get(key) {
        None => VersionCheck::Unknown,
        Some(&scene) if scene == build => VersionCheck::Comparable,
        Some(&scene) => VersionCheck::Mismatch { scene, build },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_configured_key_names_a_number_of_this_build() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("config")
            .join(crate::reconcile::tolerances::TOLERANCES_FILE_NAME);
        let tolerances = crate::reconcile::Tolerances::load(&path).expect("допуски репозитория");
        let build = of_this_build().expect("номера");
        // Опечатка в имени молча отключила бы проверку версии системы.
        for (system, key) in &tolerances.version_keys {
            assert!(build.contains_key(key), "{system}: номера «{key}» в сборке нет");
        }
    }

    #[test]
    fn an_old_scene_knows_only_the_stabilizer_number() {
        let old = of_scene(r#"{"stabilizer":{"algorithm_version":3}}"#).expect("разбор");
        assert_eq!(old, Numbers::from([(STABILIZER.to_owned(), 3)]));
        let build = of_this_build().expect("номера");
        assert_eq!(check(&old, &build, "denoise"), VersionCheck::Unknown);
        assert!(matches!(
            check(&old, &build, STABILIZER),
            VersionCheck::Mismatch { scene: 3, .. }
        ));
    }
}
