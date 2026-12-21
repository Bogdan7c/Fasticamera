//! Приложение на Android (только Android): собрать общей сборкой и держать весь процесс.
//!
//! Сборки здесь нет (sim-06): приложение собирает `app_assembly::assemble_app` — та же функция, что на ПК. Этот
//! модуль отвечает только за то, что есть у Android и нет у сборки:
//! * запуск берётся из исполняющей среды процесса (её заполнил `initialize`): конфиг, его текст, журнал;
//! * части платформы — из `android_platform`;
//! * собранное приложение лежит в статике на весь процесс: JNI-вход `runScenario` находит маршрутизатор через неё,
//!   а повторный `initialize` (новая Activity в том же процессе) не собирает приложение второй раз.

use std::sync::OnceLock;

use android_shell::package_name::PackageName;

use crate::android_platform::android_platform_parts;
use crate::app_assembly::{AppLaunch, AssembledApp, AssemblyError, LaunchLook, assemble_app};
use crate::app_directory::AppDirectory;
use crate::flight_recorder::FlightRecorderLink;
use crate::runtime::process_runtime;
use crate::runtime_config::RuntimeConfig;
use crate::scenario::observing::ObservingScenario;

/// Собранное приложение процесса. `Drop` статика в Rust не вызывается никогда: приложение живёт до смерти процесса
/// (что это значит для службы снимков — в `AssembledApp`).
static ASSEMBLED_APP: OnceLock<AssembledApp> = OnceLock::new();

/// Собирает приложение один раз на процесс; повторный вызов — no-op. `package_name` — имя пакета процесса
/// (решение 106): по нему оболочка включает датчики, не дожидаясь подключения Activity. `app_directory` — папка
/// приложения (`filesDir`): там лежат настройки и файл пресетов вида (решение 99).
pub fn ensure_installed(
    config: &RuntimeConfig,
    package_name: PackageName,
    app_directory: &AppDirectory,
) -> Result<(), AssemblyError> {
    if ASSEMBLED_APP.get().is_some() {
        return Ok(());
    }
    let runtime = process_runtime();
    let launch = AppLaunch {
        config,
        launch_config_text: runtime.launch_config_json(),
        app_directory,
        // Журнал «чёрный ящик» создан при `initialize` (один на процесс). Журнала нет — работаем без него (причина
        // уже в логе).
        flight_recorder: runtime
            .flight_recorder()
            .cloned()
            .unwrap_or_else(|| FlightRecorderLink::unavailable("initialize не создал журнал")),
        look: LaunchLook::FromLibrary,
    };
    let app = assemble_app(launch, android_platform_parts(package_name))?;
    // Гонки нет: initialize вызывается на главном потоке Android.
    // Второй `set` означает, что два вызова прошли проверку `get()` одновременно: оболочка и поток
    // маршрутизатора созданы дважды. Молча отбрасывать лишнюю сборку нельзя — это нарушение
    // инварианта «один раз на процесс», о нём громко сообщаем.
    if ASSEMBLED_APP.set(app).is_err() {
        tracing::error!(
            target: "fasticamera::shell_wiring",
            "оболочка уже установлена: повторная обвязка отброшена (initialize вызван параллельно?)"
        );
    }
    Ok(())
}

/// Передаёт наблюдающий сценарий маршрутизатору приложения процесса.
pub fn start_observing(scenario: Box<dyn ObservingScenario>) -> Result<(), String> {
    match ASSEMBLED_APP.get() {
        Some(app) => app.start_observing(scenario),
        None => Err("оболочка не установлена (initialize не прошёл)".to_owned()),
    }
}
