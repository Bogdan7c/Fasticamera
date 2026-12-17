//! Проверка каталога любой известной версии: ей пользуется бинарь `raw-series-check`.

use std::path::Path;

use serde::Serialize;

use super::error::SceneReadError;
use super::manifest::SCENE_FORMAT_VERSION;
use super::manifest_file::read_manifest_text;
use super::verify::{SceneVerifyReport, verify_scene};
use crate::manifest::FORMAT_VERSION;
use crate::verify::{VerifyReport, verify};

/// Отчёт о проверке: серия судится по своим правилам, сцена — по своим.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RecordingReport {
    Series(Box<VerifyReport>),
    Scene(Box<SceneVerifyReport>),
}

impl RecordingReport {
    /// Годна ли запись. Что это значит, решает её версия: см. `crate::verify` и `crate::scene::verify_scene`.
    pub fn is_usable(&self) -> bool {
        match self {
            Self::Series(report) => report.is_usable(),
            Self::Scene(report) => report.is_usable(),
        }
    }
}

/// Узнаёт версию и проверяет запись. `Err` — запись не читается вообще.
pub fn check_recording(directory: &Path) -> Result<RecordingReport, SceneReadError> {
    match read_manifest_text(directory)?.version {
        FORMAT_VERSION => Ok(RecordingReport::Series(Box::new(verify(directory)?))),
        SCENE_FORMAT_VERSION => Ok(RecordingReport::Scene(Box::new(verify_scene(directory)?))),
        found => Err(SceneReadError::UnsupportedVersion { found }),
    }
}
