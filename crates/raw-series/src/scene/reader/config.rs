//! Снимки конфигурации сцены: чтение с явным ответом, проверена ли сумма файла.
//!
//! У закрытой сцены у каждого файла есть печать в итоговом манифесте, и читатель сверяет с ней байты. У сцены,
//! которую оборвал сбой, итогового манифеста нет, а значит нет и печатей, но сами файлы лежат на диске целыми
//! (часть пишется одним куском сразу при сохранении). Снимки конфигурации — важнейший вход порта, поэтому
//! оборванная сцена их отдаёт, но так, что вызывающий видит: сумма не сверялась ([`super::SealCheck`]).

use std::path::Path;

use super::SceneReadError;
use crate::scene::config_part::ConfigPart;
use crate::scene::files::{CONFIG_FILE_PREFIX, CONFIG_FILE_SUFFIX, ScenePlace};
use crate::scene::manifest::ConfigFile;

/// Части конфигурации, лежащие в каталоге сцены без итога, по порядку имён файлов.
///
/// Список частей в манифесте закрытой сцены появляется только при закрытии, поэтому здесь они находятся по
/// именам файлов (как описания камер в `cameras.rs`). Файл с чужим именем в список не попадает.
pub(super) fn config_files_by_name(directory: &Path) -> Result<Vec<ConfigFile>, SceneReadError> {
    let whole_directory = |source| SceneReadError::io(ScenePlace::whole("."), source);
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(whole_directory)? {
        let file_name = entry.map_err(whole_directory)?.file_name();
        let Some(file) = file_name.to_str() else { continue };
        let Some(part) = part_of_file_name(file) else {
            continue;
        };
        found.push(ConfigFile {
            part,
            file_name: file.to_owned(),
        });
    }
    // Порядок каталога не определён: читатель называет части по порядку имён.
    found.sort_by(|left, right| left.file_name.cmp(&right.file_name));
    Ok(found)
}

/// Часть по имени файла `config-<часть>.json`; `None` — это не снимок конфигурации.
fn part_of_file_name(file_name: &str) -> Option<ConfigPart> {
    let stem = file_name
        .strip_prefix(CONFIG_FILE_PREFIX)?
        .strip_suffix(CONFIG_FILE_SUFFIX)?;
    ConfigPart::from_display_name(stem)
}

/// Файл оборванной сцены читается как лежит; обрезанный посреди записи (JSON не разбирается) не отдаётся.
pub(super) fn read_unsealed(directory: &Path, file_name: &str) -> Result<Vec<u8>, SceneReadError> {
    let place = ScenePlace::whole(file_name);
    let bytes = std::fs::read(directory.join(file_name)).map_err(|source| SceneReadError::io(place.clone(), source))?;
    if let Err(error) = serde_json::from_slice::<serde::de::IgnoredAny>(&bytes) {
        return Err(SceneReadError::Damaged {
            place,
            message: format!("сцена не закрыта, печати нет, а текст не разбирается как JSON: {error}"),
        });
    }
    Ok(bytes)
}
