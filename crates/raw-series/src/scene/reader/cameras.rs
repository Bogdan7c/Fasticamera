//! Описания камер в сцене без итога: манифеста с их списком ещё нет, поэтому они находятся по именам файлов.
//!
//! Описание пишется в начале сцены целиком, до первого кадра, так что у брошенной сцены оно есть. Печати файла в
//! начальном манифесте нет, поэтому сверить байты не с чем: читатель берёт файл как лежит, а длину и сумму
//! вычисляет сам (в закрытой сцене они берутся из манифеста и проверяются).

use std::path::Path;

use super::SceneReadError;
use crate::crc32c::crc32c;
use crate::scene::camera_description::{CameraDescriptionFile, CameraName};
use crate::scene::files::{CAMERA_DESCRIPTION_SUFFIX, ScenePlace};
use crate::sealed_json::Checksum;

/// Начало имени файла описания камеры.
const CAMERA_FILE_PREFIX: &str = "camera-";

/// Имя камеры из имени файла; `None` — это не файл описания камеры.
fn camera_of_file_name(file_name: &str) -> Option<CameraName> {
    let name = file_name
        .strip_prefix(CAMERA_FILE_PREFIX)?
        .strip_suffix(CAMERA_DESCRIPTION_SUFFIX)?;
    CameraName::new(name).ok()
}

/// Описания камер, лежащие в каталоге сцены без итога, по имени камеры.
pub(super) fn cameras_by_file_name(directory: &Path) -> Result<Vec<CameraDescriptionFile>, SceneReadError> {
    let whole_directory = |source| SceneReadError::io(ScenePlace::whole("."), source);
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(whole_directory)? {
        let file_name = entry.map_err(whole_directory)?.file_name();
        let Some(file) = file_name.to_str() else { continue };
        let Some(camera) = camera_of_file_name(file) else {
            continue;
        };
        let content = std::fs::read(directory.join(file))
            .map_err(|source| SceneReadError::io(ScenePlace::whole(file), source))?;
        found.push(CameraDescriptionFile {
            camera,
            file: file.to_owned(),
            bytes: content.len() as u64,
            crc32c: Checksum(crc32c(&content)),
        });
    }
    // Порядок каталога не определён: читатель называет камеры по порядку имён.
    found.sort_by(|left, right| left.file.cmp(&right.file));
    Ok(found)
}
