//! План виртуального устройства: какая камера играет какую сцену (`virtual-device.json`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use camera_contract::ids::CameraId;
use serde::Deserialize;

/// Имя файла плана.
pub const PLAN_FILE_NAME: &str = "virtual-device.json";

/// Почему план не прочитан.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("план устройства {path} не читается: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("план устройства {path} не разбирается: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Подмена: камера играет другую запись.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Substitution {
    /// Каталог сцены; относительный считается от папки файла плана.
    pub scene: PathBuf,
    /// Камера внутри этой сцены; не названа — камера первого отрезка основного потока.
    #[serde(default)]
    pub camera: Option<CameraId>,
}

/// Виртуальное устройство: основная сцена и подмены по камерам.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualDevicePlan {
    /// Сцена по умолчанию: каждая камера, снимавшая в ней, играет себя.
    pub scene: PathBuf,
    /// Камера устройства → чужая запись.
    #[serde(default)]
    pub cameras: BTreeMap<CameraId, Substitution>,
}

impl VirtualDevicePlan {
    /// Устройство из одной сцены.
    pub fn single(scene: impl Into<PathBuf>) -> Self {
        Self {
            scene: scene.into(),
            cameras: BTreeMap::new(),
        }
    }

    /// Читает файл плана; относительные пути сцен привязывает к его папке.
    pub fn load(path: &Path) -> Result<Self, PlanError> {
        let text = std::fs::read_to_string(path).map_err(|source| PlanError::Io {
            path: path.to_owned(),
            source,
        })?;
        let mut plan: Self = serde_json::from_str(&text).map_err(|source| PlanError::Parse {
            path: path.to_owned(),
            source,
        })?;
        let folder = path.parent().unwrap_or(Path::new(""));
        plan.scene = folder.join(&plan.scene);
        for substitution in plan.cameras.values_mut() {
            substitution.scene = folder.join(&substitution.scene);
        }
        Ok(plan)
    }
}
