//! Настройка, изменённая мышью в окне, записана в файл настроек настольной сборки и пережила перезапуск.

use std::time::{Duration, Instant};

use super::support::{
    DataDir, changed_pixels, click, gpu_turn, launch_and_show, points, save_preview, snapshot_at_rest, stop,
    yellow_pixels,
};

/// Строка переключателя «Mirror front camera» на главной странице настроек.
const MIRROR_TOGGLE_AREA: (u32, u32, u32, u32) = (860, 610, 1010, 700);
/// Сколько ждать записи файла: настройки пишет свой поток с отложенной записью.
const SETTINGS_WRITE_BUDGET: Duration = Duration::from_secs(10);

fn mirror_front(settings_text: &str) -> Option<String> {
    let settings: serde_json::Value = serde_json::from_str(settings_text).ok()?;
    find_key(&settings, "mirror_front")
}

/// Ищет ключ на любой глубине: тест проверяет значение настройки, а не устройство файла.
fn find_key(value: &serde_json::Value, key: &str) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => map
            .get(key)
            .and_then(|found| found.as_str().map(str::to_owned))
            .or_else(|| map.values().find_map(|nested| find_key(nested, key))),
        serde_json::Value::Array(items) => items.iter().find_map(|nested| find_key(nested, key)),
        _ => None,
    }
}

#[test]
fn a_setting_changed_with_the_mouse_is_written_to_the_desktop_settings_file_and_survives_a_restart() {
    let _turn = gpu_turn();
    let data = DataDir::new("settings");
    let Some(app) = launch_and_show(&data) else { return };
    let settings_path = app.directories.app_dir.join("settings.json");
    assert!(
        settings_path.starts_with(data.path()),
        "настройки лежат в папке настольной сборки, а не у телефона"
    );
    click(&app.control, points::CONTROLS_MENU);
    click(&app.control, points::MENU_SETTINGS);
    let before = snapshot_at_rest(&app.control);
    let initial = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|text| mirror_front(&text));
    assert_eq!(initial.as_deref(), Some("as_sensor"), "начальное значение «как сенсор»");
    assert_eq!(yellow_pixels(&before, MIRROR_TOGGLE_AREA), 0, "переключатель выключен");

    click(&app.control, points::MIRROR_FRONT_TOGGLE);
    let switched = snapshot_at_rest(&app.control);
    save_preview("settings_mirror_on", &switched);
    assert!(
        yellow_pixels(&switched, MIRROR_TOGGLE_AREA) > 500,
        "переключатель включён на экране"
    );
    let started = Instant::now();
    let written = loop {
        let value = std::fs::read_to_string(&settings_path)
            .ok()
            .and_then(|text| mirror_front(&text));
        if value.as_deref() == Some("like_preview") || started.elapsed() > SETTINGS_WRITE_BUDGET {
            break value;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(
        written.as_deref(),
        Some("like_preview"),
        "выбор записан в settings.json"
    );
    stop(app);

    // Перезапуск над той же папкой данных: приложение читает файл и показывает включённый переключатель.
    let Some(restarted) = launch_and_show(&data) else {
        return;
    };
    click(&restarted.control, points::CONTROLS_MENU);
    click(&restarted.control, points::MENU_SETTINGS);
    let after_restart = snapshot_at_rest(&restarted.control);
    assert_eq!(
        changed_pixels(&switched, &after_restart, MIRROR_TOGGLE_AREA),
        0,
        "после перезапуска переключатель тот же, что до него"
    );
    let reread = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|text| mirror_front(&text));
    assert_eq!(reread.as_deref(), Some("like_preview"));
    stop(restarted);
}
