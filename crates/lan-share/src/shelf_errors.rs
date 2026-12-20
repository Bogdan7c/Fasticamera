//! Перевод ошибок полки в коды протокола.
//!
//! Каждая причина полки — свой код: «нет такого», «пишется сейчас», «не закрыта», «уже удаляется»
//! и «сбой диска» ПК различает без разбора текста, и ни одна причина не сливается с другой.

use crate::error_code::ErrorCode;
use crate::reply::Reply;
use crate::shelf::{OpenFileError, RemoveSceneError, ShelfError};

/// Ответ на ошибку открытия файла.
pub(crate) fn open_file_error_reply(error: OpenFileError) -> Reply {
    match error {
        OpenFileError::InvalidName => Reply::error(ErrorCode::InvalidName, "недопустимое имя сцены или файла"),
        OpenFileError::SceneAbsent => Reply::error(ErrorCode::SceneAbsent, "такой сцены нет"),
        OpenFileError::FileAbsent => Reply::error(ErrorCode::FileAbsent, "в сцене нет такого файла"),
        OpenFileError::Recording => Reply::error(
            ErrorCode::SceneRecording,
            "сцена пишется прямо сейчас, файлы будут доступны после съёмки",
        ),
        OpenFileError::BeingRemoved => Reply::error(ErrorCode::SceneBeingRemoved, "сцена уже удаляется"),
        OpenFileError::Storage(error) => storage_failure_reply(&error),
    }
}

/// Ответ на ошибку удаления сцены.
pub(crate) fn remove_scene_error_reply(error: RemoveSceneError) -> Reply {
    match error {
        RemoveSceneError::InvalidName => Reply::error(ErrorCode::InvalidName, "недопустимое имя сцены"),
        RemoveSceneError::Absent => Reply::error(ErrorCode::SceneAbsent, "такой сцены нет"),
        RemoveSceneError::Recording => {
            Reply::error(ErrorCode::SceneRecording, "сцена пишется прямо сейчас, удалить нельзя")
        }
        RemoveSceneError::Unfinished => {
            Reply::error(ErrorCode::SceneUnfinished, "сцена не закрыта, по сети её не удаляют")
        }
        RemoveSceneError::BeingRemoved => Reply::error(ErrorCode::SceneBeingRemoved, "сцена уже удаляется"),
        RemoveSceneError::Storage(error) => storage_failure_reply(&error),
    }
}

/// Ответ на сбой чтения списка.
pub(crate) fn list_error_reply(error: ShelfError) -> Reply {
    match error {
        ShelfError::Storage(error) => storage_failure_reply(&error),
    }
}

/// Сбой накопителя: подробности — в журнал, клиенту — код `storage_failure`.
pub(crate) fn storage_failure_reply(error: &std::io::Error) -> Reply {
    tracing::warn!(%error, "lan-share: сбой накопителя при обслуживании запроса");
    Reply::error(ErrorCode::StorageFailure, "сбой накопителя на телефоне")
}
