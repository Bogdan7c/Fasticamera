//! Приложение со сценой для сквозных проверок: запуск, точки экрана телефона 1080×2412, команды агента и чтение
//! журнала прогона.

use std::path::PathBuf;

use fasticamera_desktop::cli::{RepoDefaults, SceneSelection, SimulatorArgs};
use fasticamera_desktop::test_dirs::ScratchDir;
use serde_json::Value;

use super::scenes::{SceneSpec, write_scene_from};
use super::{InProcessApp, start_headless_configured};

/// Сколько настоящего времени даётся остановке приложения.
const STOP_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
/// Затвор (в видео — старт и стоп записи).
pub const SHUTTER: (u32, u32) = (540, 2033);
/// Пауза и продолжение записи.
pub const PAUSE_BUTTON: (u32, u32) = (141, 2033);
/// Тумблер RAW в режиме фото.
pub const RAW_TOGGLE: (u32, u32) = (486, 317);
/// Кнопка второй камеры в режиме видео.
pub const DUAL_CAM_BUTTON: (u32, u32) = (427, 317);
/// Вкладка VIDEO из режима фото.
pub const VIDEO_TAB: (u32, u32) = (339, 2268);
/// Вкладка PHOTO из режима видео.
pub const PHOTO_TAB_FROM_VIDEO: (u32, u32) = (738, 2268);
/// Вкладка калибровки из режима фото.
pub const CALIBRATION_TAB: (u32, u32) = (745, 2268);
/// Кнопка меню (три точки) справа от затвора в режиме фото.
pub const CONTROLS_MENU: (u32, u32) = (939, 2031);
/// Середина видоискателя: точка колеса.
pub const VIEWFINDER_CENTER: (u32, u32) = (540, 1180);

/// Что меняет проверка в запуске сверх сцены.
#[derive(Default)]
pub struct SceneLaunch {
    /// Поверх основы конфига запуска: разделы объекта заменяются целиком.
    pub config: Option<Value>,
    /// Файл `virtual-device.json` вместо одной сцены; сцены из него пишет `prepare`.
    pub device_file: Option<&'static str>,
}

/// Приложение на сцене `main`, записанной по `spec`. `None` — видеокарты нет и пропуск разрешён.
pub fn start_scene(label: &str, spec: SceneSpec) -> Option<InProcessApp> {
    start_scene_with(label, spec, SceneLaunch::default(), |_| {})
}

/// То же с изменениями запуска; `prepare` пишет в папку данных остальные сцены.
pub fn start_scene_with(
    label: &str,
    spec: SceneSpec,
    launch: SceneLaunch,
    prepare: impl FnOnce(&std::path::Path),
) -> Option<InProcessApp> {
    let scratch = ScratchDir::new(label).expect("временная папка");
    let scene = scratch.path().join("main");
    write_scene_from(&scene, "main", spec);
    prepare(scratch.path());
    let selection = match launch.device_file {
        Some(text) => {
            let file = scratch.path().join("virtual-device.json");
            std::fs::write(&file, text).expect("файл устройства");
            SceneSelection::DeviceFile(file)
        }
        None => SceneSelection::Scene(scene),
    };
    let config_path = launch_config(&scratch, launch.config);
    start_headless_configured(
        scratch,
        SimulatorArgs {
            selection: Some(selection),
            ..SimulatorArgs::default()
        },
        config_path,
    )
}

/// Основа конфига из репозитория, а с изменениями — их копия в папке проверки.
fn launch_config(scratch: &ScratchDir, changes: Option<Value>) -> PathBuf {
    let base = RepoDefaults::from_build_location().config_path;
    let Some(Value::Object(changes)) = changes else {
        return base;
    };
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(&base).expect("основа конфига")).expect("JSON основы");
    let root = config.as_object_mut().expect("объект");
    root.extend(changes);
    let path = scratch.path().join("launch-config.json");
    std::fs::write(&path, config.to_string()).expect("конфиг проверки");
    path
}

/// Команда агента, которая обязана пройти.
pub fn send(app: &InProcessApp, line: &str) -> Value {
    let reply = app.command(line);
    assert_eq!(reply["ok"], true, "{line}: {reply}");
    reply
}

pub fn tap(app: &InProcessApp, (x, y): (u32, u32)) {
    send(app, &format!("tap {x} {y}"));
}

/// Колесо в середине видоискателя: больше нуля — приблизить.
pub fn wheel(app: &InProcessApp, lines: i32) {
    let (x, y) = VIEWFINDER_CENTER;
    send(app, &format!("wheel {x} {y} {lines}"));
}

/// Текст пометки с ключом `key`; `None` — пометки нет.
pub fn notice(app: &InProcessApp, key: &str) -> Option<String> {
    let reply = send(app, "notices");
    reply["report"]
        .as_array()
        .expect("пометки")
        .iter()
        .find(|line| line["key"] == key)
        .map(|line| line["text"].as_str().expect("текст").to_owned())
}

/// Кадры сцены, отданные приложению на основную камеру, по порядку журнала прогона.
pub fn delivered_frames(app: &InProcessApp) -> Vec<Value> {
    replay_journal(app)
        .into_iter()
        .filter(|line| line["kind"] == "frame" && line["outcome"] == "delivered" && line["role"] == "primary")
        .collect()
}

/// Останавливает приложение: без сбоев и быстро, в каком бы темпе ни шла сцена.
pub fn stop_quickly(app: InProcessApp) {
    let started = std::time::Instant::now();
    assert_eq!(app.stop(), Vec::<String>::new());
    let took = started.elapsed();
    assert!(took < STOP_LIMIT, "остановка тянулась {took:?}");
}

/// Строки журнала прогона `replay.jsonl` этого запуска.
pub fn replay_journal(app: &InProcessApp) -> Vec<Value> {
    json_lines(&app.session().run_dir.join("replay.jsonl"))
}

/// Разбирает файл «объект на строку»; недописанная последняя строка идущего журнала пропускается.
pub fn json_lines(path: &std::path::Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let complete = text.rfind('\n').map_or("", |end| &text[..end]);
    complete
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("строка {line:?}: {error}")))
        .collect()
}
