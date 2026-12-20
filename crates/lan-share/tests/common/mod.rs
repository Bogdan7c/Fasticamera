//! Общая обвязка интеграционных тестов: фальшивая полка, клиент HTTP, запуск сервера.
//!
//! Все тесты ходят в сервер через настоящие сокеты на петле: на проводе проверяется то, что
//! увидит ПК, а не внутренние вызовы.
#![allow(dead_code, unused_imports)]
// Вспомогательный код тестов: падение с понятным сообщением и есть способ сообщить о сбое обвязки.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod fake_shelf;
mod flood_service;
mod http_client;
mod scratch_dir;

pub use fake_shelf::{FakeShelf, ForcedOpenError, RemoveOutcome};
pub use flood_service::FloodService;
pub use http_client::HttpClient;
pub use scratch_dir::ScratchDir;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use lan_share::{LanService, LanShareConfig, LanShareServer, SceneFilesService, ShareIdentity};

/// Крайний срок ожидания события в тестах. До него доходит только сломанный сервер:
/// здоровый отвечает за миллисекунды, поэтому срок щедрый (машина может быть загружена).
pub const EVENT_DEADLINE: Duration = Duration::from_secs(30);

/// Окно, в которое «ничего не пришло» считается доказанным: молчание нельзя ждать как событие,
/// его проверяют ограниченным окном. Окно только удлиняет тест, а ложно красным его не сделать.
pub const SILENCE_WINDOW: Duration = Duration::from_millis(300);

/// Настройки для тестов: порт выбирает система, шаги маленькие (чтобы файл шёл многими шагами),
/// сроки короткие там, где тест их проверяет, и щедрые там, где нет.
pub fn test_config() -> LanShareConfig {
    LanShareConfig {
        bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        max_connections: 16,
        send_step_bytes: 64 * 1024,
        idle_timeout: EVENT_DEADLINE,
        request_head_timeout: EVENT_DEADLINE,
        send_stall_timeout: EVENT_DEADLINE,
        gate_poll: Duration::from_millis(10),
        stop_deadline: Duration::from_secs(5),
        close_linger: Duration::from_millis(200),
        ..LanShareConfig::default()
    }
}

/// Личность для тестов.
pub fn test_identity() -> ShareIdentity {
    ShareIdentity {
        package: "dev.fasticamera.test".to_string(),
        device: "Test Phone".to_string(),
    }
}

/// Служба сцен над фальшивой полкой.
pub fn scene_service(shelf: &Arc<FakeShelf>) -> Arc<dyn LanService> {
    Arc::new(SceneFilesService::new(Arc::clone(shelf) as Arc<_>, test_identity()))
}

/// Сервер с произвольным набором служб.
pub fn start_server(config: LanShareConfig, services: Vec<Arc<dyn LanService>>) -> LanShareServer {
    LanShareServer::start(config, services).expect("сервер запускается")
}

/// Сервер только со службой сцен.
pub fn start_scene_server(shelf: &Arc<FakeShelf>, config: LanShareConfig) -> LanShareServer {
    LanShareServer::start(config, vec![scene_service(shelf)]).expect("сервер запускается")
}

/// Детерминированное содержимое файла: любой сдвиг или потеря байта меняет результат.
pub fn pattern_bytes(length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| ((index.wrapping_mul(31) ^ (index >> 8)) % 251) as u8)
        .collect()
}

/// Сравнение байтов с понятным сообщением (не печатает мегабайты).
pub fn assert_same_bytes(actual: &[u8], expected: &[u8], what: &str) {
    assert_eq!(actual.len(), expected.len(), "{what}: длина");
    if let Some(index) = actual.iter().zip(expected).position(|(left, right)| left != right) {
        panic!(
            "{what}: первое расхождение на байте {index}: {} против {}",
            actual[index], expected[index]
        );
    }
}
