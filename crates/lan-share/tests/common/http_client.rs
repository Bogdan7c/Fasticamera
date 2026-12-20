//! Минимальный клиент HTTP для тестов: ровно столько, сколько нужно, чтобы смотреть на провод.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use super::EVENT_DEADLINE;

/// Ответ целиком.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| panic!("тело не JSON ({error}): {:?}", self.body))
    }

    /// Поле `error` из JSON-ошибки протокола.
    pub fn error_code(&self) -> String {
        self.json()["error"]
            .as_str()
            .unwrap_or_else(|| panic!("у ответа нет поля error: {:?}", self.body))
            .to_string()
    }
}

/// Заголовок ответа без тела.
#[derive(Debug)]
pub struct ResponseHead {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl ResponseHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn content_length(&self) -> u64 {
        self.header("content-length")
            .expect("Content-Length есть")
            .parse()
            .expect("Content-Length — число")
    }
}

pub struct HttpClient {
    stream: TcpStream,
    pending: Vec<u8>,
}

impl HttpClient {
    pub fn connect(port: u16) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("подключение к серверу");
        stream.set_read_timeout(Some(EVENT_DEADLINE)).expect("срок чтения");
        Self {
            stream,
            pending: Vec::new(),
        }
    }

    pub fn set_read_timeout(&self, timeout: Duration) {
        self.stream.set_read_timeout(Some(timeout)).expect("срок чтения");
    }

    pub fn send_raw(&mut self, text: &str) {
        self.stream.write_all(text.as_bytes()).expect("запись запроса");
    }

    pub fn send_request(&mut self, method: &str, path: &str, extra_headers: &[(&str, &str)]) {
        let mut text = format!("{method} {path} HTTP/1.1\r\nHost: test\r\n");
        for (name, value) in extra_headers {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        text.push_str("\r\n");
        self.send_raw(&text);
    }

    pub fn request(&mut self, method: &str, path: &str, extra_headers: &[(&str, &str)]) -> Response {
        self.send_request(method, path, extra_headers);
        self.read_response()
    }

    pub fn get(&mut self, path: &str) -> Response {
        self.request("GET", path, &[])
    }

    pub fn get_range(&mut self, path: &str, range: &str) -> Response {
        self.request("GET", path, &[("Range", range)])
    }

    /// Читает заголовок ответа; тело остаётся в сокете.
    pub fn read_head(&mut self) -> io::Result<ResponseHead> {
        let end = loop {
            if let Some(position) = self.pending.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
            let mut chunk = [0u8; 4096];
            let received = self.stream.read(&mut chunk)?;
            if received == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "соединение закрыто до конца заголовка",
                ));
            }
            self.pending.extend_from_slice(&chunk[..received]);
        };
        let head_bytes: Vec<u8> = self.pending.drain(..end).collect();
        let text = String::from_utf8(head_bytes).expect("заголовок в UTF-8");
        let mut lines = text.split("\r\n");
        let status_line = lines.next().expect("строка статуса");
        let status = status_line
            .split(' ')
            .nth(1)
            .expect("код в строке статуса")
            .parse()
            .expect("код — число");
        let headers = lines
            .filter(|line| !line.is_empty())
            .map(|line| {
                let (name, value) = line.split_once(':').expect("заголовок с двоеточием");
                (name.to_string(), value.trim().to_string())
            })
            .collect();
        Ok(ResponseHead { status, headers })
    }

    /// Читает ровно `length` байт тела.
    pub fn read_body(&mut self, length: usize) -> io::Result<Vec<u8>> {
        let mut body = Vec::with_capacity(length);
        let from_pending = length.min(self.pending.len());
        body.extend(self.pending.drain(..from_pending));
        let mut chunk = vec![0u8; 256 * 1024];
        while body.len() < length {
            let want = (length - body.len()).min(chunk.len());
            let received = self.stream.read(&mut chunk[..want])?;
            if received == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "соединение закрыто посреди тела",
                ));
            }
            body.extend_from_slice(&chunk[..received]);
        }
        Ok(body)
    }

    /// Читает ответ целиком (по `Content-Length`).
    pub fn read_response(&mut self) -> Response {
        let head = self.read_head().expect("заголовок ответа");
        let length = usize::try_from(head.content_length()).expect("длина помещается в память");
        let body = self.read_body(length).expect("тело ответа");
        Response {
            status: head.status,
            headers: head.headers,
            body,
        }
    }

    /// Читает и выбрасывает байты, пока не придёт `expected` или соединение не закроется;
    /// возвращает сколько прочитано и последние байты. Не копит файл в памяти.
    pub fn drain_counting(&mut self, expected: u64) -> io::Result<(u64, Vec<u8>)> {
        let mut total = 0u64;
        let mut tail: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 1024 * 1024];
        let from_pending = std::mem::take(&mut self.pending);
        total += from_pending.len() as u64;
        tail.extend_from_slice(&from_pending);
        while total < expected {
            let received = match self.stream.read(&mut chunk) {
                Ok(0) => return Ok((total, tail)),
                Ok(received) => received,
                Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe) => {
                    return Ok((total, tail));
                }
                Err(error) => return Err(error),
            };
            total += received as u64;
            tail.extend_from_slice(&chunk[..received]);
            let keep_from = tail.len().saturating_sub(64);
            tail.drain(..keep_from);
        }
        Ok((total, tail))
    }

    /// Читает до закрытия сервером; `Ok` — дошли до конца потока (или сброс), `Err` — срок вышел.
    pub fn read_until_closed(&mut self) -> io::Result<u64> {
        let mut total = self.pending.len() as u64;
        self.pending.clear();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(total),
                Ok(received) => total += received as u64,
                Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe) => {
                    return Ok(total);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Читает и считает байты, пока сервер не замолчит на `window`. Возвращает, сколько прочитано.
    /// Так проверяется «тело замерло»: после тишины в окне поток считается остановленным.
    pub fn drain_until_silent(&mut self, window: Duration) -> u64 {
        let mut total = self.pending.len() as u64;
        self.pending.clear();
        self.stream.set_read_timeout(Some(window)).expect("срок чтения");
        let mut chunk = vec![0u8; 1024 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(received) => total += received as u64,
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
                Err(error) => panic!("чтение при проверке тишины: {error}"),
            }
        }
        self.stream.set_read_timeout(Some(EVENT_DEADLINE)).expect("срок чтения");
        total
    }

    /// Читает не дольше `window`: `true`, если за это время не пришло ни одного байта.
    pub fn stays_silent_for(&mut self, window: Duration) -> bool {
        if !self.pending.is_empty() {
            return false;
        }
        self.stream.set_read_timeout(Some(window)).expect("срок чтения");
        let mut byte = [0u8; 1];
        let outcome = self.stream.read(&mut byte);
        self.stream.set_read_timeout(Some(EVENT_DEADLINE)).expect("срок чтения");
        match outcome {
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => true,
            Ok(1) => {
                self.pending.push(byte[0]);
                false
            }
            Ok(_) | Err(_) => false,
        }
    }

    pub fn shutdown_write(&self) {
        self.stream.shutdown(Shutdown::Write).expect("закрытие записи");
    }
}
