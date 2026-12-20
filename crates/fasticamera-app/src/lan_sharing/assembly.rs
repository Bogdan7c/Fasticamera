//! Сборка владельца раздачи в composition root: секция конфига запуска + каталог сцен + паспорт телефона.

use std::sync::Arc;

use camera_screen::SceneSharingSwitch;
use lan_share::{SceneShelf, ShareIdentity};

use super::addresses::SystemNetworkAddresses;
use super::control::SharingParts;
use super::handle::SceneSharingHandle;
use super::section::{LanShareSection, SharingStartPin};
use crate::device_config::DeviceConfig;
use crate::scene_recording::SceneCatalog;

const LOG_TARGET: &str = "fasticamera::lan_sharing";
/// Имя пакета, если Kotlin его не прислал: пакет release-сборки (`applicationId` в `android/app/build.gradle.kts`).
const FALLBACK_PACKAGE_NAME: &str = "dev.fasticamera";
/// Название телефона в ответе `/v1/info`, если паспорт телефона не прислан.
const UNKNOWN_DEVICE_NAME: &str = "unknown device";

/// Собирает владельца раздачи над каталогом сцен. `None` — секция не годится (её уже проверил разбор конфига, поэтому
/// это только защита): раздачи не будет, камера работает.
pub fn assemble_scene_sharing(
    section: &LanShareSection,
    device: &DeviceConfig,
    catalog: &SceneCatalog,
    journal: frame_journal::JournalSink,
) -> Option<SceneSharingHandle> {
    let settings = match section.settings() {
        Ok(settings) => settings,
        Err(error) => {
            tracing::error!(target: LOG_TARGET, %error, "настройки раздачи сцен не годятся: раздачи не будет");
            return None;
        }
    };
    let initial_intent = match section.start {
        Some(SharingStartPin::On) => SceneSharingSwitch::On,
        Some(SharingStartPin::Off) | None => SceneSharingSwitch::Off,
    };
    let parts = SharingParts {
        shelf: Arc::new(catalog.clone()) as Arc<dyn SceneShelf>,
        identity: identity_of(section, device),
        settings,
        addresses: Arc::new(SystemNetworkAddresses),
    };
    Some(SceneSharingHandle::new(parts, initial_intent).with_journal(journal))
}

/// Кто мы для `/v1/info`: пакет из конфига и «производитель модель» телефона.
fn identity_of(section: &LanShareSection, device: &DeviceConfig) -> ShareIdentity {
    let package = section
        .package
        .clone()
        .unwrap_or_else(|| FALLBACK_PACKAGE_NAME.to_owned());
    let device_name = match (device.make.as_deref(), device.model.as_deref()) {
        (Some(make), Some(model)) => format!("{} {}", make.trim(), model.trim()),
        (None, Some(model)) => model.trim().to_owned(),
        (Some(make), None) => make.trim().to_owned(),
        (None, None) => UNKNOWN_DEVICE_NAME.to_owned(),
    };
    ShareIdentity {
        package,
        device: device_name,
    }
}

#[cfg(test)]
#[path = "assembly_tests.rs"]
mod tests;
