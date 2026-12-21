use std::path::Path;

use super::*;
use crate::test_dirs::ScratchDir;

#[test]
fn scenes_root_expands_home_and_keeps_absolute_paths() {
    let home_based = ToolConfig {
        scenes_root: "~/captures".to_owned(),
    };
    let root = home_based.scenes_root(Some(Path::new("/h"))).unwrap();
    assert_eq!(root, Path::new("/h/captures"));
    assert!(matches!(home_based.scenes_root(None), Err(SettingsError::NoHome(_))));

    let absolute = ToolConfig {
        scenes_root: "/data/scenes".to_owned(),
    };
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
