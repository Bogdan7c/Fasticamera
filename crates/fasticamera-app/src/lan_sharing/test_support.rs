//! Подпорки тестов владельца раздачи (только `cfg(test)`): настоящий каталог сцен, настоящий сервер на петле,
//! подставной ТОЛЬКО источник адреса Wi-Fi (на машине разработчика Wi-Fi может не быть) и маленький HTTP-клиент.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_screen::SceneSharingStatus;
use lan_share::{LanShareConfig, SceneShelf, ShareIdentity};

use super::addresses::NetworkAddresses;
use super::control::SharingParts;
use super::handle::SceneSharingHandle;
use super::section::SharingSettings;
use crate::scene_directory_fixtures::ScratchRoot;
use crate::scene_recording::SceneCatalog;

/// Адрес «Wi-Fi», которым распоряжается тест.
pub(crate) struct FixedAddresses(Mutex<Option<Ipv4Addr>>);

impl FixedAddresses {
    pub(crate) fn new(address: Option<Ipv4Addr>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(address)))
    }

    pub(crate) fn set(&self, address: Option<Ipv4Addr>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = address;
    }
}

impl NetworkAddresses for FixedAddresses {
    fn current(&self) -> Option<Ipv4Addr> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Настройки на петле: порт выбирает система, шаги маленькие (передача идёт многими шагами), сроки короткие.
pub(crate) fn loopback_settings() -> SharingSettings {
    SharingSettings {
        server: LanShareConfig {
            bind_address: Ipv4Addr::LOCALHOST.into(),
            port: 0,
            send_step_bytes: 64 * 1024,
            gate_poll: Duration::from_millis(20),
            stop_deadline: Duration::from_secs(2),
            ..LanShareConfig::default()
        },
        network_check: Duration::from_millis(40),
        pause_close_wait: Duration::from_secs(3),
    }
}

/// Стенд: временный корень сцен, настоящий каталог, подставной адрес и владелец раздачи над ними.
pub(crate) struct SharingRig {
    pub(crate) root: ScratchRoot,
    pub(crate) catalog: SceneCatalog,
    pub(crate) addresses: Arc<FixedAddresses>,
    pub(crate) handle: SceneSharingHandle,
}

impl SharingRig {
    /// Стенд с Wi-Fi `127.0.0.1` и выключенной раздачей.
    pub(crate) fn new(label: &str) -> Self {
        Self::with_settings(label, loopback_settings(), Some(Ipv4Addr::LOCALHOST))
    }

    pub(crate) fn with_settings(label: &str, settings: SharingSettings, address: Option<Ipv4Addr>) -> Self {
        let root = ScratchRoot::new(label);
        let catalog = SceneCatalog::new(root.path().to_path_buf());
        let addresses = FixedAddresses::new(address);
        let handle = SceneSharingHandle::new(
            SharingParts {
                shelf: Arc::new(catalog.clone()) as Arc<dyn SceneShelf>,
                identity: ShareIdentity {
                    package: "dev.fasticamera.test".to_owned(),
                    device: "Test Phone".to_owned(),
                },
                settings,
                addresses: Arc::clone(&addresses) as Arc<dyn NetworkAddresses>,
            },
            camera_screen::SceneSharingSwitch::Off,
        );
        Self {
            root,
            catalog,
            addresses,
            handle,
        }
    }

    /// Ждёт факта `Ready` и возвращает адрес сервера для сокета.
    pub(crate) fn wait_ready(&self) -> SocketAddr {
        let status = wait_for_status(&self.handle, "Ready", |status| {
            matches!(status, SceneSharingStatus::Ready { .. })
        });
        match status {
            SceneSharingStatus::Ready { address } => address.parse().expect("адрес в факте — это ip:порт"),
            other => unreachable!("ждали Ready, получили {other:?}"),
        }
    }
}

/// Ждёт, пока последний факт владельца удовлетворит условию (не дольше 10 с).
pub(crate) fn wait_for_status(
    handle: &SceneSharingHandle,
    what: &str,
    condition: impl Fn(&SceneSharingStatus) -> bool,
) -> SceneSharingStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, status) = handle.status_snapshot();
        if condition(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "не дождались факта {what}, последний: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ждёт, пока условие станет истинным (не дольше 10 с).
pub(crate) fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Разобранный заголовок ответа.
#[derive(Debug)]
pub(crate) struct ResponseHead {
    pub(crate) status: u16,
    headers: Vec<(String, String)>,
}

impl ResponseHead {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn content_length(&self) -> Option<u64> {
        self.header("content-length").and_then(|value| value.parse().ok())
    }
}

/// Открытый запрос: читать ответ можно по частям.
pub(crate) struct OpenRequest {
    pub(crate) reader: BufReader<TcpStream>,
    pub(crate) head: ResponseHead,
}

/// Отправляет запрос и читает только заголовок ответа; тело читает вызывающий.
pub(crate) fn open_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    range: Option<&str>,
) -> io::Result<OpenRequest> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let range_line = range.map(|value| format!("Range: {value}\r\n")).unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{range_line}\r\n"
    )?;
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("строка статуса: {status_line:?}")))?;
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
    Ok(OpenRequest {
        reader,
        head: ResponseHead { status, headers },
    })
}

/// Запрос целиком: заголовок и всё тело до конца ответа.
pub(crate) fn request_to_end(
    address: SocketAddr,
    method: &str,
    path: &str,
    range: Option<&str>,
) -> io::Result<(ResponseHead, Vec<u8>)> {
    let mut open = open_request(address, method, path, range)?;
    let mut body = Vec::new();
    // Обрыв посреди тела (остановка сервера) для вызывающего — просто короткое тело.
    let _ = open.reader.read_to_end(&mut body);
    Ok((open.head, body))
}

/// Код ошибки из JSON-тела `{"error":"<код>",...}`.
pub(crate) fn error_code_of(body: &[u8]) -> String {
    let value: serde_json::Value = serde_json::from_slice(body).expect("тело ошибки — JSON");
    value["error"].as_str().expect("в теле есть поле error").to_owned()
}

/// Подключается ли ещё что-то к адресу: `false` — порт закрыт и соединение отвергнуто.
pub(crate) fn port_accepts_connections(address: SocketAddr) -> bool {
    TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok()
}
