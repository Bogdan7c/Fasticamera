//! Почему приложение не собрано (sim-06).
//!
//! Это отказы, после которых приложения нет вовсе: оболочка не встала, вшитый профиль битый, хранилище не открылось,
//! поток маршрутизатора не создан. Отказ видеокарты или камеры сюда НЕ попадает: это деградация с причиной
//! (`RenderRuntime::unavailable`, `CameraServices::unavailable`), приложение с ней живёт, как и до общей сборки.
//!
//! Тексты вариантов те же, что были у ошибки Android-сборки (`ShellWiringError`): их читает человек в строке
//! `native initialize failed` журнала телефона, и общая сборка их не меняет.

use shell_contract::thermal_policy::ThermalPolicyConfigError;

use crate::denoise_profiles::DenoiseProfileError;
use crate::lens_shading_profile::LensShadingProfileError;

/// Почему приложение не собрано.
#[derive(Debug, thiserror::Error)]
pub enum AssemblyError {
    /// Платформа не поставила оболочку (на Android — `android_shell::android::install`). Текст — платформы, без
    /// приставки: так же он выглядел до общей сборки.
    #[error(transparent)]
    ShellInstall(#[from] ShellInstallFailure),
    #[error("тепловая политика: {0}")]
    ThermalPolicy(#[from] ThermalPolicyConfigError),
    #[error("поток маршрутизатора не создан: {0}")]
    RouterThread(std::io::Error),
    /// Профиль калибровки виньетирования вшит в сборку и битый.
    #[error("профиль калибровки виньетирования: {0}")]
    LensShadingProfile(#[from] LensShadingProfileError),
    #[error("профили шумодава видоискателя: {0}")]
    DenoiseProfile(#[from] DenoiseProfileError),
    /// Конфиг хранилища пресетов вида не годится (его проверяет и `RuntimeConfig::from_json`: сюда доходит только в обход).
    #[error("хранилище пресетов вида: {0}")]
    LookPresets(#[from] look_presets::ConfigError),
    /// Конфиг хранилища настроек не годится (его проверяет и `RuntimeConfig::from_json`: сюда доходит только в обход).
    #[error("хранилище настроек: {0}")]
    AppConfig(#[from] app_config::ConfigError),
    /// Вид, заданный запуском, библиотека пресетов не приняла.
    #[error("вид запуска: {0}")]
    LaunchLook(#[from] look_contract::PresetError),
}

/// Отказ платформы поставить оболочку: ошибка платформы как есть.
///
/// Сборка не знает, какой бывает отказ у конкретной платформы (у Android — `ShellInstallError`, у ПК — свой), поэтому
/// держит его как непрозрачную ошибку и показывает её текст без изменений.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ShellInstallFailure(Box<dyn std::error::Error + Send + Sync>);

impl ShellInstallFailure {
    /// Отказ из ошибки платформы: текст и причина цепочки сохраняются.
    pub fn from_platform_error(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self(Box::new(error))
    }

    /// Отказ, у которого есть только словесная причина (подставная платформа теста, будущая платформа ПК без окна).
    pub fn with_reason(reason: impl Into<String>) -> Self {
        Self(reason.into().into())
    }
}
