//! Разбор заголовка запроса из байтов.
//!
//! Принимает только то, что нужно протоколу v1: строка запроса, заголовки, без тела.
//! Всё, что не так, — `RequestError`, и сервер отвечает 400 и закрывает соединение.

use std::net::SocketAddr;

use crate::percent::{self, PercentError};
use crate::range::RangeRequest;
use crate::request::{HttpVersion, Method, Request};

/// Почему запрос не разобрался. Тексты уходят клиенту в поле `message`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RequestError {
    #[error("заголовок запроса не в кодировке UTF-8")]
    NotUtf8,
    #[error("строка запроса не похожа на «МЕТОД путь HTTP/1.1»")]
    MalformedRequestLine,
    #[error("поддерживаются только HTTP/1.0 и HTTP/1.1")]
    UnsupportedVersion,
    #[error("путь должен начинаться с «/»")]
    PathNotAbsolute,
    #[error("заголовок «{0}» записан неверно")]
    MalformedHeader(String),
    #[error("тело запроса не поддерживается: протоколу v1 оно не нужно")]
    BodyNotAllowed,
    #[error("в пути неверная запись процентов: {0}")]
    BadPath(#[from] PercentError),
}

/// Разбирает заголовок запроса (без завершающей пустой строки или вместе с ней).
pub(crate) fn parse_request(head: &[u8], peer: SocketAddr) -> Result<Request, RequestError> {
    let text = std::str::from_utf8(head).map_err(|_| RequestError::NotUtf8)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(RequestError::MalformedRequestLine)?;
    let (method, target, version) = split_request_line(request_line)?;

    let (raw_path, segments) = split_target(target)?;

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| RequestError::MalformedHeader(line.to_string()))?;
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(RequestError::MalformedHeader(name.to_string()));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }

    reject_request_body(&headers)?;
    let range = headers
        .iter()
        .find(|(name, _)| name == "range")
        .map_or(RangeRequest::Absent, |(_, value)| RangeRequest::parse(value));

    Ok(Request {
        method,
        raw_path,
        segments,
        headers,
        range,
        version,
        peer,
    })
}

fn split_request_line(line: &str) -> Result<(Method, &str, HttpVersion), RequestError> {
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(RequestError::MalformedRequestLine);
    };
    let version = match version {
        "HTTP/1.1" => HttpVersion::Http11,
        "HTTP/1.0" => HttpVersion::Http10,
        _ => return Err(RequestError::UnsupportedVersion),
    };
    let method = match method {
        "GET" => Method::Get,
        "DELETE" => Method::Delete,
        "" => return Err(RequestError::MalformedRequestLine),
        other => Method::Other(other.to_string()),
    };
    Ok((method, target, version))
}

/// Делит цель запроса на путь и сегменты. Строка запроса (`?…`) отбрасывается: протокол v1 её не использует.
fn split_target(target: &str) -> Result<(String, Vec<String>), RequestError> {
    if !target.starts_with('/') {
        return Err(RequestError::PathNotAbsolute);
    }
    let path = target.split_once('?').map_or(target, |(path, _query)| path);
    // Сначала режем по «/», потом раскодируем каждый сегмент (см. percent.rs).
    let segments = path[1..]
        .split('/')
        .map(percent::decode_segment)
        .collect::<Result<Vec<_>, _>>()?;
    // Путь «/» — это ноль сегментов, а не один пустой.
    let segments = if path == "/" { Vec::new() } else { segments };
    Ok((path.to_string(), segments))
}

fn reject_request_body(headers: &[(String, String)]) -> Result<(), RequestError> {
    for (name, value) in headers {
        match name.as_str() {
            "transfer-encoding" => return Err(RequestError::BodyNotAllowed),
            "content-length" => {
                let length: u64 = value
                    .parse()
                    .map_err(|_| RequestError::MalformedHeader("content-length".into()))?;
                if length != 0 {
                    return Err(RequestError::BodyNotAllowed);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> SocketAddr {
        "127.0.0.1:40000".parse().expect("адрес")
    }

    fn parse(text: &str) -> Result<Request, RequestError> {
        parse_request(text.as_bytes(), peer())
    }

    #[test]
    fn parses_method_path_headers_and_range() {
        let request =
            parse("GET /v1/scenes/a%20b/files/series.json?x=1 HTTP/1.1\r\nHost: x\r\nRange: bytes=5-\r\n\r\n")
                .expect("запрос разбирается");
        assert_eq!(request.method(), &Method::Get);
        assert_eq!(request.raw_path(), "/v1/scenes/a%20b/files/series.json");
        assert_eq!(request.segments(), ["v1", "scenes", "a b", "files", "series.json"]);
        assert_eq!(request.header("HOST"), Some("x"));
        assert_eq!(request.range(), RangeRequest::Bytes { first: 5, last: None });
        assert!(request.wants_keep_alive());
        assert_eq!(request.peer(), peer());
    }

    #[test]
    fn root_path_has_no_segments_and_trailing_slash_gives_empty_segment() {
        assert!(parse("GET / HTTP/1.1\r\n\r\n").expect("корень").segments().is_empty());
        assert_eq!(
            parse("GET /v1/info/ HTTP/1.1\r\n\r\n").expect("слэш").segments(),
            ["v1", "info", ""]
        );
    }

    #[test]
    fn encoded_slash_stays_inside_one_segment_and_dots_are_not_normalised() {
        let request = parse("GET /v1/scenes/a%2Fb/files/%2e%2e HTTP/1.1\r\n\r\n").expect("запрос");
        assert_eq!(request.segments(), ["v1", "scenes", "a/b", "files", ".."]);
        let request = parse("GET /v1/scenes/x/../files HTTP/1.1\r\n\r\n").expect("запрос");
        assert_eq!(request.segments(), ["v1", "scenes", "x", "..", "files"]);
    }

    #[test]
    fn keep_alive_depends_on_version_and_connection_header() {
        assert!(
            !parse("GET / HTTP/1.1\r\nConnection: close\r\n\r\n")
                .expect("запрос")
                .wants_keep_alive()
        );
        assert!(!parse("GET / HTTP/1.0\r\n\r\n").expect("запрос").wants_keep_alive());
        assert!(
            parse("GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
                .expect("запрос")
                .wants_keep_alive()
        );
    }

    #[test]
    fn unknown_method_is_kept_for_the_service_to_refuse() {
        let request = parse("POST /v1/info HTTP/1.1\r\n\r\n").expect("запрос");
        assert_eq!(request.method(), &Method::Other("POST".to_string()));
    }

    #[test]
    fn malformed_requests_are_rejected() {
        assert_eq!(parse("GET /\r\n\r\n").unwrap_err(), RequestError::MalformedRequestLine);
        assert_eq!(
            parse("GET / HTTP/2\r\n\r\n").unwrap_err(),
            RequestError::UnsupportedVersion
        );
        assert_eq!(
            parse("GET v1 HTTP/1.1\r\n\r\n").unwrap_err(),
            RequestError::PathNotAbsolute
        );
        assert!(matches!(
            parse("GET / HTTP/1.1\r\nbroken\r\n\r\n").unwrap_err(),
            RequestError::MalformedHeader(_)
        ));
        assert_eq!(
            parse("GET / HTTP/1.1\r\nContent-Length: 5\r\n\r\n").unwrap_err(),
            RequestError::BodyNotAllowed
        );
        assert_eq!(
            parse("GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap_err(),
            RequestError::BodyNotAllowed
        );
        assert!(matches!(
            parse("GET /%zz HTTP/1.1\r\n\r\n").unwrap_err(),
            RequestError::BadPath(_)
        ));
        assert_eq!(parse_request(&[0xff, 0xfe], peer()).unwrap_err(), RequestError::NotUtf8);
    }

    #[test]
    fn zero_content_length_is_fine() {
        assert!(parse("GET / HTTP/1.1\r\nContent-Length: 0\r\n\r\n").is_ok());
    }
}
