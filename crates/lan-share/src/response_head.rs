//! Сборка и отправка заголовка ответа.

use std::io::{self, Write};
use std::net::TcpStream;

use crate::reply::{BodyLength, Reply};

/// Что сервер решил про соединение после этого ответа (то, что уходит в заголовок `Connection`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionMode {
    /// Оставить для следующего запроса.
    KeepAlive,
    /// Закрыть после ответа.
    Close,
}

impl ConnectionMode {
    /// Решение для ответа: держим соединение, только если клиент не против и ответ это допускает.
    pub(crate) fn decide(client_wants_keep_alive: bool, reply: &Reply) -> Self {
        if client_wants_keep_alive && !reply.must_close() {
            Self::KeepAlive
        } else {
            Self::Close
        }
    }
}

/// Собирает заголовок ответа в текст.
pub(crate) fn build_response_head(reply: &Reply, mode: ConnectionMode) -> String {
    let status = reply.status();
    let mut head = format!("HTTP/1.1 {} {}\r\n", status.code(), status.reason());
    for (name, value) in reply.headers() {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let BodyLength::Exact(length) = reply.length() {
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    head.push_str(match mode {
        ConnectionMode::KeepAlive => "Connection: keep-alive\r\n",
        ConnectionMode::Close => "Connection: close\r\n",
    });
    head.push_str("\r\n");
    head
}

/// Отправляет заголовок целиком (он маленький, срок молчания стоит на сокете).
pub(crate) fn write_response_head(stream: &mut TcpStream, reply: &Reply, mode: ConnectionMode) -> io::Result<()> {
    stream.write_all(build_response_head(reply, mode).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::MemoryBody;
    use crate::error_code::ErrorCode;
    use crate::status::Status;

    #[test]
    fn head_has_status_headers_length_and_connection() {
        let reply = Reply::error(ErrorCode::NotFound, "нет").with_header("X-Test", "1");
        let head = build_response_head(&reply, ConnectionMode::KeepAlive);
        assert!(head.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(head.contains("X-Test: 1\r\n"));
        assert!(head.contains("Content-Length: "));
        assert!(head.contains("Connection: keep-alive\r\n"));
        assert!(head.ends_with("\r\n\r\n"));
        let closing = build_response_head(&reply, ConnectionMode::Close);
        assert!(closing.contains("Connection: close\r\n"));
    }

    #[test]
    fn mode_keeps_connection_only_when_client_and_reply_both_allow_it() {
        let ordinary = Reply::error(ErrorCode::NotFound, "нет");
        assert_eq!(ConnectionMode::decide(true, &ordinary), ConnectionMode::KeepAlive);
        assert_eq!(ConnectionMode::decide(false, &ordinary), ConnectionMode::Close);
        let live = Reply::new(Status::Ok, BodyLength::Unknown, Box::new(MemoryBody::empty()));
        assert_eq!(ConnectionMode::decide(true, &live), ConnectionMode::Close);
        let closing = Reply::error(ErrorCode::BadRequest, "x").closing_connection();
        assert_eq!(ConnectionMode::decide(true, &closing), ConnectionMode::Close);
    }

    #[test]
    fn unknown_length_has_no_content_length() {
        let reply = Reply::new(Status::Ok, BodyLength::Unknown, Box::new(MemoryBody::empty()));
        let head = build_response_head(&reply, ConnectionMode::Close);
        assert!(!head.contains("Content-Length"));
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
    }
}
