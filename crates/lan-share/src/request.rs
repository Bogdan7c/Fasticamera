//! Разобранный запрос, который сервер показывает службам.
//!
//! Служба видит запрос уже готовым: метод, раскодированные сегменты пути, заголовки, диапазон.
//! Сырых байтов и устройства сокета у неё нет, поэтому службу можно проверять без сети.

use std::net::SocketAddr;

use crate::range::RangeRequest;

/// Метод запроса. Протокол v1 знает два; остальные служба отвергает кодом 405.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// Чтение.
    Get,
    /// Удаление.
    Delete,
    /// Любой другой метод (запоминаем имя для сообщения об ошибке).
    Other(String),
}

/// Версия HTTP запроса: от неё зависит, держать ли соединение по умолчанию.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpVersion {
    Http10,
    Http11,
}

/// Разобранный запрос.
#[derive(Debug, Clone)]
pub struct Request {
    pub(crate) method: Method,
    pub(crate) raw_path: String,
    pub(crate) segments: Vec<String>,
    /// Имена заголовков — в нижнем регистре.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) range: RangeRequest,
    pub(crate) version: HttpVersion,
    pub(crate) peer: SocketAddr,
}

impl Request {
    /// Метод запроса.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// Путь как пришёл, без строки запроса и без раскодирования.
    pub fn raw_path(&self) -> &str {
        &self.raw_path
    }

    /// Сегменты пути, каждый раскодирован отдельно: `%2F` внутри сегмента остаётся символом `/`.
    /// Путь `/v1/info` даёт `["v1", "info"]`, путь `/` — пустой список.
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// Значение заголовка по имени (регистр имени не важен).
    pub fn header(&self, name: &str) -> Option<&str> {
        let wanted = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(header_name, _)| *header_name == wanted)
            .map(|(_, value)| value.as_str())
    }

    /// Что клиент попросил заголовком `Range`.
    pub fn range(&self) -> RangeRequest {
        self.range
    }

    /// Адрес клиента.
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// Хочет ли клиент оставить соединение после ответа (keep-alive).
    pub(crate) fn wants_keep_alive(&self) -> bool {
        let tokens: Vec<String> = self
            .header("connection")
            .map(|value| {
                value
                    .split(',')
                    .map(|token| token.trim().to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        match self.version {
            HttpVersion::Http11 => !tokens.iter().any(|token| token == "close"),
            HttpVersion::Http10 => tokens.iter().any(|token| token == "keep-alive"),
        }
    }
}
