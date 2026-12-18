//! Полное описание камеры (характеристики целиком) по требованию — для записи сцены (E97). Только Android.
//!
//! Описание — около 190 КБ один раз на сцену на камеру. Берётся не из каталога бэкенда (тот живёт на потоке камеры
//! и разбирает только нужные поля), а через собственный короткоживущий `ACameraManager`: так источник можно звать
//! с любого потока приложения, не трогая поток камеры.

use std::sync::Arc;

use camera_contract::ids::CameraId;
use camera_contract::raw_metadata::{CameraDescriptionSource, DescriptionError};

use crate::diagnostics::BackendDiagnostics;
use crate::full_result::write_full_blob;

use super::manager::CameraManager;

/// Источник полного описания камер на Camera2 NDK.
pub struct AndroidCameraDescriptionSource {
    diagnostics: Arc<BackendDiagnostics>,
}

impl AndroidCameraDescriptionSource {
    pub(super) fn new(diagnostics: Arc<BackendDiagnostics>) -> Self {
        Self { diagnostics }
    }
}

impl CameraDescriptionSource for AndroidCameraDescriptionSource {
    fn full_description(&self, camera: &CameraId) -> Result<Vec<u8>, DescriptionError> {
        let unavailable = |reason: String| DescriptionError::Unavailable {
            camera: camera.clone(),
            reason,
        };
        let manager = CameraManager::create().map_err(|failure| unavailable(failure.to_string()))?;
        let known_ids = manager
            .camera_ids()
            .map_err(|failure| unavailable(failure.to_string()))?;
        if !known_ids.iter().any(|id| id == camera.as_str()) {
            return Err(DescriptionError::UnknownCamera { camera: camera.clone() });
        }
        let characteristics = manager
            .characteristics(camera.as_str())
            .map_err(|failure| unavailable(failure.to_string()))?;
        let mut blob = Vec::new();
        write_full_blob(&characteristics.view(), self.diagnostics.full_result(), &mut blob);
        Ok(blob)
    }
}
