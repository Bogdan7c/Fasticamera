//! Снимки конфигурации, с которыми идёт сцена: настройки пользователя, конфиг запуска, вид, профили устройства.
//!
//! Сцену воспроизводят на другой машине (ПК), поэтому в ней лежит то, что действовало в момент записи, как текст.
//! Источников несколько видов; каждый читается в момент старта сцены, а не при сборке: человек меняет настройки.
//!
//! # Что делаем при сбое источника
//! Часть конфигурации — справка к сцене, а не её содержимое: сцену она не останавливает. Нет файла (настройки ещё не
//! сохранялись), файл не читается или в нём не JSON — часть пропускается, причина идёт в лог. Формат сцены принимает
//! только JSON, поэтому невалидный текст отбрасывается здесь, а не ломает сцену на старте.

use std::path::PathBuf;

use raw_series::scene::{ConfigPart, ProfileName};
use raw_series_recorder::ConfigSnapshot;
use serde::de::IgnoredAny;

use crate::denoise_profiles::EmbeddedProfileText;
use crate::scene_recording::SceneConfigSource;

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Откуда берётся текст одной части конфигурации.
pub enum ConfigTextSource {
    /// Файл в папке приложения: читается при каждом снимке (настройки меняются).
    File { part: ConfigPart, path: PathBuf },
    /// Готовый текст (конфиг запуска не меняется за жизнь процесса, профили вшиты в сборку).
    Text { part: ConfigPart, json_text: String },
    /// Текст строит приложение в момент снимка (текущий вид из памяти службы вида); `None` — сейчас нечего дать.
    Provider {
        part: ConfigPart,
        build: Box<dyn Fn() -> Option<String> + Send + Sync>,
    },
}

impl ConfigTextSource {
    /// Вшитые профили устройства как части сцены; профиль с неподходящим именем пропускается с записью в лог.
    pub fn device_profiles(profiles: &[EmbeddedProfileText]) -> Vec<Self> {
        profiles
            .iter()
            .filter_map(|profile| match ProfileName::new(profile.name) {
                Ok(name) => Some(Self::Text {
                    part: ConfigPart::DeviceProfile { name },
                    json_text: profile.json_text.to_owned(),
                }),
                Err(error) => {
                    tracing::error!(target: LOG_TARGET, %error, "профиль устройства не попадёт в сцену");
                    None
                }
            })
            .collect()
    }

    fn part(&self) -> &ConfigPart {
        match self {
            Self::File { part, .. } | Self::Text { part, .. } | Self::Provider { part, .. } => part,
        }
    }

    /// Текст части; `None` — части нет (причина уже в логе).
    fn read(&self) -> Option<String> {
        match self {
            Self::File { part, path } => match std::fs::read_to_string(path) {
                Ok(text) => Some(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::info!(target: LOG_TARGET, %part, ?path, "файла части конфигурации нет: сцена без неё");
                    None
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %part, ?path, %error, "файл части конфигурации не прочитан: сцена без неё");
                    None
                }
            },
            Self::Text { json_text, .. } => Some(json_text.clone()),
            Self::Provider { build, .. } => build(),
        }
    }
}

/// Часть сцены «вид»: рецепт, который действует СЕЙЧАС (ручки и основа активного пресета с правками), и файл пресетов
/// как он лежит на диске (если есть). Файл может отставать от живого рецепта (запись на диск отложена), поэтому
/// рецепт важнее: он и есть то, с чем снималась сцена. `None` — рецепт не сериализовался (причина в логе).
pub fn look_snapshot_text(active_recipe: &impl serde::Serialize, presets_file: &std::path::Path) -> Option<String> {
    let recipe = match serde_json::to_value(active_recipe) {
        Ok(recipe) => recipe,
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, %error, "рецепт вида не превратился в JSON: сцена без части «вид»");
            return None;
        }
    };
    let presets = match std::fs::read_to_string(presets_file) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text).ok(),
        // Файла нет — пресеты ещё не сохранялись (встроенные), это не сбой.
        Err(_) => None,
    };
    let snapshot = serde_json::json!({ "active_recipe": recipe, "presets_file": presets });
    Some(snapshot.to_string())
}

/// Источник снимков конфигурации сцены.
pub struct SceneConfigTexts {
    sources: Vec<ConfigTextSource>,
}

impl SceneConfigTexts {
    pub fn new(sources: Vec<ConfigTextSource>) -> Self {
        Self { sources }
    }
}

impl SceneConfigSource for SceneConfigTexts {
    fn snapshots(&self) -> Vec<ConfigSnapshot> {
        self.sources
            .iter()
            .filter_map(|source| {
                let json_text = source.read()?;
                let part = source.part().clone();
                // Формат хранит только JSON: проверка здесь превращает мусор в запись лога, а не в отказ сцены.
                if let Err(error) = serde_json::from_str::<IgnoredAny>(&json_text) {
                    tracing::warn!(target: LOG_TARGET, %part, %error, "часть конфигурации не JSON: сцена без неё");
                    return None;
                }
                Some(ConfigSnapshot { part, json_text })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fasticamera-config-source-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("временный каталог");
        dir
    }

    #[test]
    fn a_file_is_read_at_snapshot_time_so_later_changes_reach_the_scene() {
        let dir = temp_dir("fresh");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"a":1}"#).expect("запись");
        let texts = SceneConfigTexts::new(vec![ConfigTextSource::File {
            part: ConfigPart::AppSettings,
            path: path.clone(),
        }]);
        assert_eq!(texts.snapshots()[0].json_text, r#"{"a":1}"#);

        std::fs::write(&path, r#"{"a":2}"#).expect("запись");
        assert_eq!(
            texts.snapshots()[0].json_text,
            r#"{"a":2}"#,
            "настройки изменились между сценами"
        );
        std::fs::remove_dir_all(dir).expect("уборка");
    }

    #[test]
    fn a_missing_file_a_broken_file_and_an_empty_provider_are_skipped_but_valid_parts_stay() {
        let dir = temp_dir("skips");
        let broken = dir.join("broken.json");
        std::fs::write(&broken, "{not json").expect("запись");
        let texts = SceneConfigTexts::new(vec![
            ConfigTextSource::File {
                part: ConfigPart::AppSettings,
                path: dir.join("absent.json"),
            },
            ConfigTextSource::File {
                part: ConfigPart::Look,
                path: broken,
            },
            ConfigTextSource::Provider {
                part: ConfigPart::Look,
                build: Box::new(|| None),
            },
            ConfigTextSource::Text {
                part: ConfigPart::LaunchConfig,
                json_text: r#"{"raw_scene":{}}"#.to_owned(),
            },
        ]);

        let snapshots = texts.snapshots();

        assert_eq!(snapshots.len(), 1, "остался только годный источник");
        assert_eq!(snapshots[0].part, ConfigPart::LaunchConfig);
        std::fs::remove_dir_all(dir).expect("уборка");
    }

    #[test]
    fn provider_text_and_device_profiles_become_named_parts() {
        let profiles = [EmbeddedProfileText {
            name: "noise-profile",
            json_text: r#"{"k":3}"#,
        }];
        let mut sources = ConfigTextSource::device_profiles(&profiles);
        sources.push(ConfigTextSource::Provider {
            part: ConfigPart::Look,
            build: Box::new(|| Some(r#"{"look":"as_eye"}"#.to_owned())),
        });
        let snapshots = SceneConfigTexts::new(sources).snapshots();

        let parts: Vec<String> = snapshots.iter().map(|snapshot| snapshot.part.to_string()).collect();
        assert_eq!(parts, ["device-profile-noise-profile", "look"]);
        assert_eq!(snapshots[1].json_text, r#"{"look":"as_eye"}"#);
    }

    #[test]
    fn the_look_snapshot_carries_the_live_recipe_and_the_presets_file_when_it_exists() {
        let dir = temp_dir("look");
        let file = dir.join("look-presets.json");
        let recipe = serde_json::json!({"base": "neutral", "warmth": 0.25});

        let without_file = look_snapshot_text(&recipe, &file).expect("рецепт есть");
        let parsed: serde_json::Value = serde_json::from_str(&without_file).expect("JSON");
        assert_eq!(parsed["active_recipe"]["warmth"], 0.25);
        assert!(parsed["presets_file"].is_null(), "файла пресетов ещё нет");

        std::fs::write(&file, r#"{"version":3}"#).expect("запись");
        let with_file: serde_json::Value =
            serde_json::from_str(&look_snapshot_text(&recipe, &file).expect("рецепт есть")).expect("JSON");
        assert_eq!(with_file["presets_file"]["version"], 3);
        std::fs::remove_dir_all(dir).expect("уборка");
    }

    #[test]
    fn a_profile_with_an_unsafe_name_is_dropped_instead_of_poisoning_the_scene() {
        let profiles = [
            EmbeddedProfileText {
                name: "Bad Name",
                json_text: "{}",
            },
            EmbeddedProfileText {
                name: "good-name",
                json_text: "{}",
            },
        ];
        let sources = ConfigTextSource::device_profiles(&profiles);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].part().to_string(), "device-profile-good-name");
    }
}
