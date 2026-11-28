//! Каталог снимка в хранилище медиа (`MediaStore.Images.Media.RELATIVE_PATH`), проверенный при построении.
//!
//! MediaStore принимает для изображений только корни `DCIM/` и `Pictures/`; всё остальное платформа отвергает уже
//! при вставке записи, то есть после нажатия затвора. Поэтому путь проверяется здесь, когда план собирается, а
//! снимок с негодным путём не доходит до рабочего потока.

use std::sync::Arc;

/// Допустимые корни каталога для изображений в MediaStore.
const ALLOWED_ROOTS: [&str; 2] = ["DCIM", "Pictures"];

/// Каталог по умолчанию: стандартный каталог камеры Android.
pub const DEFAULT_MEDIA_FOLDER: &str = "DCIM/Camera";

/// Почему путь не годится.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidMediaPath {
    #[error("путь пустой")]
    Empty,
    #[error("путь не должен начинаться с `/` или содержать `\\`")]
    NotRelative,
    #[error("в пути есть пустой сегмент (`//` или `/` в конце)")]
    EmptySegment,
    #[error("сегмент `..` в пути запрещён")]
    ParentSegment,
    #[error("в пути есть управляющий символ")]
    ControlCharacter,
    #[error("корень пути должен быть `DCIM` или `Pictures`, и под ним нужен хотя бы один каталог")]
    RootNotAllowed,
}

/// Относительный путь каталога снимка, например `DCIM/Camera`. Клонируется дёшево (общая строка): едет в плане,
/// фактах кадра и запросе черновика.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MediaRelativePath(Arc<str>);

impl MediaRelativePath {
    /// Проверяет и принимает путь.
    pub fn new(path: &str) -> Result<Self, InvalidMediaPath> {
        if path.is_empty() {
            return Err(InvalidMediaPath::Empty);
        }
        if path.starts_with('/') || path.contains('\\') {
            return Err(InvalidMediaPath::NotRelative);
        }
        if path.chars().any(char::is_control) {
            return Err(InvalidMediaPath::ControlCharacter);
        }
        let segments: Vec<&str> = path.split('/').collect();
        if segments.iter().any(|segment| segment.is_empty()) {
            return Err(InvalidMediaPath::EmptySegment);
        }
        if segments.contains(&"..") {
            return Err(InvalidMediaPath::ParentSegment);
        }
        // Корень проверяем после остальных причин: ошибка называет самую конкретную из них.
        if segments.len() < 2 || !ALLOWED_ROOTS.contains(&segments[0]) {
            return Err(InvalidMediaPath::RootNotAllowed);
        }
        Ok(Self(Arc::from(path)))
    }

    /// Путь как строка для платформы.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for MediaRelativePath {
    fn default() -> Self {
        Self(Arc::from(DEFAULT_MEDIA_FOLDER))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_roots_with_a_subfolder_are_accepted() {
        for good in ["DCIM/Camera", "Pictures/Fasticamera", "Pictures/a/b"] {
            assert_eq!(
                MediaRelativePath::new(good).as_ref().map(MediaRelativePath::as_str),
                Ok(good)
            );
        }
    }

    #[test]
    fn bad_paths_are_rejected_with_the_specific_reason() {
        let cases = [
            ("", InvalidMediaPath::Empty),
            ("/DCIM/Camera", InvalidMediaPath::NotRelative),
            ("DCIM\\Camera", InvalidMediaPath::NotRelative),
            ("DCIM//Camera", InvalidMediaPath::EmptySegment),
            ("DCIM/Camera/", InvalidMediaPath::EmptySegment),
            ("DCIM/../Download", InvalidMediaPath::ParentSegment),
            ("DCIM/Ca\nmera", InvalidMediaPath::ControlCharacter),
            ("Download/Camera", InvalidMediaPath::RootNotAllowed),
            ("DCIM", InvalidMediaPath::RootNotAllowed),
            ("dcim/Camera", InvalidMediaPath::RootNotAllowed),
        ];
        for (path, expected) in cases {
            assert_eq!(MediaRelativePath::new(path), Err(expected), "путь {path:?}");
        }
    }

    #[test]
    fn default_is_the_android_camera_folder_and_is_itself_valid() {
        assert_eq!(MediaRelativePath::default().as_str(), "DCIM/Camera");
        assert_eq!(
            MediaRelativePath::new(DEFAULT_MEDIA_FOLDER),
            Ok(MediaRelativePath::default())
        );
    }
}
