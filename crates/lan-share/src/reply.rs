//! Ответ службы: статус, заголовки, длина и источник тела.

use serde::Serialize;

use crate::body::{BodySource, MemoryBody};
use crate::error_code::ErrorCode;
use crate::status::Status;

/// Длина тела. Тело без известной длины (живой поток, проба) закрывает соединение после себя:
/// chunked в протоколе v1 нет, конец тела клиент узнаёт по закрытию.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyLength {
    /// Длина известна и объявляется в `Content-Length`.
    Exact(u64),
    /// Длина неизвестна.
    Unknown,
}

/// Что делать с соединением после ответа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionAfterReply {
    /// Оставить для следующего запроса, если клиент не против и длина тела известна.
    KeepIfPossible,
    /// Закрыть в любом случае.
    Close,
}

/// Ответ на запрос.
pub struct Reply {
    status: Status,
    headers: Vec<(String, String)>,
    length: BodyLength,
    connection: ConnectionAfterReply,
    body: Box<dyn BodySource>,
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Reply")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("length", &self.length)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl Reply {
    /// Ответ с произвольным источником тела.
    pub fn new(status: Status, length: BodyLength, body: Box<dyn BodySource>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            length,
            connection: ConnectionAfterReply::KeepIfPossible,
            body,
        }
    }

    /// Ответ с JSON из памяти.
    pub fn json<T: Serialize>(status: Status, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => Self::from_memory(status, "application/json; charset=utf-8", bytes),
            Err(error) => {
                // Сериализация простых структур не падает; если упала — честно сообщаем сбоем 500.
                tracing::error!(%error, "lan-share: не удалось собрать JSON-ответ");
                Self::from_memory(
                    Status::InternalServerError,
                    "application/json; charset=utf-8",
                    r#"{"error":"storage_failure","message":"не удалось собрать ответ"}"#
                        .as_bytes()
                        .to_vec(),
                )
                .closing_connection()
            }
        }
    }

    /// Ответ-ошибка протокола: JSON `{"error": код, "message": текст}`.
    pub fn error(code: ErrorCode, message: &str) -> Self {
        #[derive(Serialize)]
        struct ErrorBody<'a> {
            error: &'a str,
            message: &'a str,
        }
        Self::json(
            code.status(),
            &ErrorBody {
                error: code.as_str(),
                message,
            },
        )
    }

    fn from_memory(status: Status, content_type: &str, bytes: Vec<u8>) -> Self {
        let body = MemoryBody::new(bytes);
        let length = BodyLength::Exact(body.len());
        Self::new(status, length, Box::new(body)).with_header("Content-Type", content_type)
    }

    /// Добавляет заголовок. Служебные символы перевода строки вырезаются: значение не должно
    /// «дописать» чужой заголовок или ответ.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        let clean = |text: &str| {
            text.chars()
                .filter(|symbol| *symbol != '\r' && *symbol != '\n')
                .collect::<String>()
        };
        self.headers.push((clean(name), clean(value)));
        self
    }

    /// Требует закрыть соединение после ответа.
    #[must_use]
    pub fn closing_connection(mut self) -> Self {
        self.connection = ConnectionAfterReply::Close;
        self
    }

    /// Код ответа.
    pub fn status(&self) -> Status {
        self.status
    }

    /// Длина тела.
    pub fn length(&self) -> BodyLength {
        self.length
    }

    /// Значение заголовка по имени (регистр не важен).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Нужно ли закрыть соединение после ответа независимо от желания клиента.
    pub(crate) fn must_close(&self) -> bool {
        self.connection == ConnectionAfterReply::Close || self.length == BodyLength::Unknown
    }

    pub(crate) fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub(crate) fn into_body(self) -> Box<dyn BodySource> {
        self.body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_reply_carries_code_message_and_length() {
        let reply = Reply::error(ErrorCode::SceneRecording, "сцена пишется");
        assert_eq!(reply.status(), Status::Conflict);
        let BodyLength::Exact(length) = reply.length() else {
            panic!("у ответа-ошибки длина известна");
        };
        let expected = serde_json::to_vec(&serde_json::json!({"error": "scene_recording", "message": "сцена пишется"}))
            .expect("JSON");
        assert_eq!(length, expected.len() as u64);
        assert!(
            reply
                .header("content-type")
                .is_some_and(|value| value.starts_with("application/json"))
        );
        assert!(!reply.must_close());
    }

    #[test]
    fn unknown_length_and_explicit_close_force_connection_close() {
        let live = Reply::new(Status::Ok, BodyLength::Unknown, Box::new(MemoryBody::empty()));
        assert!(live.must_close());
        let closing = Reply::error(ErrorCode::BadRequest, "x").closing_connection();
        assert!(closing.must_close());
    }

    #[test]
    fn header_values_cannot_inject_new_lines() {
        let reply = Reply::error(ErrorCode::NotFound, "x").with_header("X-Test", "a\r\nSet-Cookie: b");
        assert_eq!(reply.header("x-test"), Some("aSet-Cookie: b"));
    }
}
