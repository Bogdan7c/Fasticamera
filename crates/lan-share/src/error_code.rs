//! Коды ошибок протокола v1: один каталог для всех служб.
//!
//! Код (`not_found`, `scene_recording`…) — часть протокола: по нему ПК понимает причину,
//! не разбирая русский текст. Каждому коду отвечает один статус HTTP.

use crate::status::Status;

/// Код ошибки протокола.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// 400: запрос не разобрался.
    BadRequest,
    /// 400: имя сцены или файла недопустимо.
    InvalidName,
    /// 404: нет такого пути.
    NotFound,
    /// 404: нет такой сцены.
    SceneAbsent,
    /// 404: в сцене нет такого файла.
    FileAbsent,
    /// 405: метод для этого пути не поддерживается.
    MethodNotAllowed,
    /// 409: сцена пишется прямо сейчас.
    SceneRecording,
    /// 409: сцена не закрыта (оборвана).
    SceneUnfinished,
    /// 409: сцена уже удаляется.
    SceneBeingRemoved,
    /// 416: запрошенный отрезок файла невыполним.
    RangeNotSatisfiable,
    /// 500: сбой накопителя.
    StorageFailure,
    /// 503: все места для соединений заняты.
    TooManyConnections,
}

impl ErrorCode {
    /// Код ошибки в JSON-ответе.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::InvalidName => "invalid_name",
            Self::NotFound => "not_found",
            Self::SceneAbsent => "scene_absent",
            Self::FileAbsent => "file_absent",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::SceneRecording => "scene_recording",
            Self::SceneUnfinished => "scene_unfinished",
            Self::SceneBeingRemoved => "scene_being_removed",
            Self::RangeNotSatisfiable => "range_not_satisfiable",
            Self::StorageFailure => "storage_failure",
            Self::TooManyConnections => "too_many_connections",
        }
    }

    /// Статус HTTP, с которым уходит эта ошибка.
    pub const fn status(self) -> Status {
        match self {
            Self::BadRequest | Self::InvalidName => Status::BadRequest,
            Self::NotFound | Self::SceneAbsent | Self::FileAbsent => Status::NotFound,
            Self::MethodNotAllowed => Status::MethodNotAllowed,
            Self::SceneRecording | Self::SceneUnfinished | Self::SceneBeingRemoved => Status::Conflict,
            Self::RangeNotSatisfiable => Status::RangeNotSatisfiable,
            Self::StorageFailure => Status::InternalServerError,
            Self::TooManyConnections => Status::ServiceUnavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_has_its_protocol_string_and_status() {
        let table = [
            (ErrorCode::BadRequest, "bad_request", 400),
            (ErrorCode::InvalidName, "invalid_name", 400),
            (ErrorCode::NotFound, "not_found", 404),
            (ErrorCode::SceneAbsent, "scene_absent", 404),
            (ErrorCode::FileAbsent, "file_absent", 404),
            (ErrorCode::MethodNotAllowed, "method_not_allowed", 405),
            (ErrorCode::SceneRecording, "scene_recording", 409),
            (ErrorCode::SceneUnfinished, "scene_unfinished", 409),
            (ErrorCode::SceneBeingRemoved, "scene_being_removed", 409),
            (ErrorCode::RangeNotSatisfiable, "range_not_satisfiable", 416),
            (ErrorCode::StorageFailure, "storage_failure", 500),
            (ErrorCode::TooManyConnections, "too_many_connections", 503),
        ];
        for (code, text, status) in table {
            assert_eq!(code.as_str(), text);
            assert_eq!(code.status().code(), status, "статус для {text}");
        }
    }
}
