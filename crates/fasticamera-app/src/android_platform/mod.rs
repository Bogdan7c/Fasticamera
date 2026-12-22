//! Части платформы Android для общей сборки приложения (sim-06).
//!
//! Здесь только то, что знает про Android: оболочка `android-shell` (JNI, NDK), показ на окне Android с импортом
//! `AHardwareBuffer`, камера Camera2 NDK, ADPF, logcat. Само приложение собирает `app_assembly::assemble_app` —
//! та же функция, что на ПК.

mod camera;
mod display;
mod shell;

use std::sync::Arc;

use android_shell::android::AndroidPerformanceHints;
use android_shell::package_name::PackageName;
use shell_contract::time_source::SystemTimeSource;

use crate::app_assembly::{PerformanceHintSupport, PlatformParts};
use crate::event_router::LogcatScenarioOutput;

/// Части платформы Android. Ничего не ставит и не запускает: оболочку, показ и камеру зовёт общая сборка в своих
/// точках запуска.
pub(crate) fn android_platform_parts(package_name: PackageName) -> PlatformParts {
    PlatformParts {
        shell: Box::new(shell::AndroidShellPlatform { package_name }),
        display: Box::new(display::AndroidDisplayPlatform),
        camera: Box::new(camera::AndroidCameraPlatform),
        // ADPF: поток рендера сам создаст сессию на себя, если её включит конфиг или команда сценария.
        performance_hints: PerformanceHintSupport::Platform(Arc::new(AndroidPerformanceHints::new())),
        scenario_output: Box::new(LogcatScenarioOutput::default()),
        // На телефоне часы настоящие: сроки и метки приложения идут так же, как до порта.
        time: SystemTimeSource::shared(),
    }
}
