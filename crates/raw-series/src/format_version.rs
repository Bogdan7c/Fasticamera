//! Версия формата каталога: читается ПЕРВОЙ, отдельно от остальных полей манифеста.
//!
//! Раньше читатель разбирал весь манифест и только потом смотрел на версию. На манифесте другой версии
//! такой разбор падает раньше проверки — «нет поля `requested`» вместо «версия 2 не поддерживается».
//! Поэтому версия вынимается маленькой структурой, которой остальные поля безразличны.

use serde::Deserialize;

use crate::manifest::{FORMAT_MARKER, ManifestIoError, ManifestReadError};
use crate::place::{FilePlace, SeriesFile};

/// Только то, что обязано быть в манифесте любой версии.
#[derive(Debug, Deserialize)]
struct FormatProbe {
    format: String,
    version: u32,
}

/// Версия из текста манифеста. Чужой маркер формата — ошибка; сама версия здесь не судится:
/// поддерживать ли её, решает вызывающий.
pub(crate) fn probe_version(manifest_text: &[u8]) -> Result<u32, ManifestReadError> {
    let probe: FormatProbe = serde_json::from_slice(manifest_text).map_err(|source| ManifestIoError::Json {
        place: FilePlace::whole(SeriesFile::Manifest),
        source,
    })?;
    if probe.format != FORMAT_MARKER {
        return Err(ManifestReadError::UnsupportedFormat {
            found_format: probe.format,
            found_version: probe.version,
        });
    }
    Ok(probe.version)
}
