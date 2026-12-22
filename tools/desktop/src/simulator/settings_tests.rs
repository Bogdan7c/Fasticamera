use std::path::Path;

use super::*;
use crate::test_dirs::ScratchDir;

/// Конфиг из репозитория с другой папкой сцен: заодно проверяется, что он разбирается.
fn config_with_root(scenes_root: &str) -> ToolConfig {
    let mut config = ToolConfig::load(&crate::cli::RepoDefaults::from_build_location().tool_config_path).unwrap();
    config.scenes_root = scenes_root.to_owned();
    config
}

#[test]
fn scenes_root_expands_home_and_keeps_absolute_paths() {
    let home_based = config_with_root("~/captures");
    let root = home_based.scenes_root(Some(Path::new("/h"))).unwrap();
    assert_eq!(root, Path::new("/h/captures"));
    assert!(matches!(home_based.scenes_root(None), Err(SettingsError::NoHome(_))));

    let absolute = config_with_root("/data/scenes");
    assert_eq!(absolute.scenes_root(None).unwrap(), Path::new("/data/scenes"));
}

#[test]
fn repeat_choice_survives_a_restart_and_a_broken_file_is_named() {
    let scratch = ScratchDir::new("prefs").unwrap();
    // Файла нет — повтор включён.
    assert!(Preferences::load(scratch.path()).unwrap().repeat);
    Preferences { repeat: false }.save(scratch.path()).unwrap();
    let loaded = Preferences::load(scratch.path()).unwrap();
    assert_eq!(loaded.at_end(), EndOfMaterial::HoldLastFrame);

    std::fs::write(scratch.path().join(PREFERENCES_FILE_NAME), "не json").unwrap();
    assert!(matches!(
        Preferences::load(scratch.path()),
        Err(SettingsError::Parse { .. })
    ));
}
