//! Настройки сервера раздачи.
//!
//! Все числа сервера живут здесь, в именованных константах: ни один срок и ни один предел
//! не зашит в код соединений. Приложение берёт `LanShareConfig::default()` и меняет нужные поля
//! (порт, сроки), тесты ставят совсем короткие сроки.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use crate::error::StartError;
use crate::peer::PeerPolicy;

/// Порт по умолчанию. Порты 47100–47107 заняты старым способом `direct` (nc), поэтому 47110.
pub const DEFAULT_PORT: u16 = 47110;
/// Сколько соединений одновременно. ПК качает до 8 файлов сразу и ОТДЕЛЬНЫМ соединением спрашивает `/v1/info`,
/// почему все они замолчали (съёмка или обрыв), поэтому предел вдвое выше числа потоков: вопрос не должен
/// упереться в отказ.
pub const DEFAULT_MAX_CONNECTIONS: usize = 16;
/// Предел размера заголовка запроса. Запросы протокола v1 — десятки байт, 16 КиБ с большим запасом.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 16 * 1024;
/// Шаг отдачи файла: между шагами сервер проверяет остановку. 4 МиБ — компромисс между числом
/// системных вызовов и скоростью реакции на остановку и на заслонку.
pub const DEFAULT_SEND_STEP_BYTES: u64 = 4 * 1024 * 1024;
/// Сколько соединение может молчать между запросами (keep-alive), прежде чем сервер его закроет.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Сколько даётся на то, чтобы дослать заголовок запроса целиком после первого байта.
pub const DEFAULT_REQUEST_HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// Срок молчания при отправке: клиент, который не читает дольше, отключается.
pub const DEFAULT_SEND_STALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Как часто служба, у которой «пока нечего слать», проверяет, не пора ли продолжить.
pub const DEFAULT_GATE_POLL: Duration = Duration::from_millis(250);
/// За какое время `stop` обязан вернуться, даже если какой-то поток завис.
pub const DEFAULT_STOP_DEADLINE: Duration = Duration::from_secs(3);
/// Сколько после ответа-«закрываю» сервер дочитывает остаток запроса клиента, чтобы закрытие
/// не превратилось в RST и клиент не потерял ответ.
pub const DEFAULT_CLOSE_LINGER: Duration = Duration::from_millis(500);

/// Настройки сервера. Поля открыты: это набор независимых чисел без общего инварианта,
/// а допустимость проверяет `validate` при запуске.
#[derive(Debug, Clone)]
pub struct LanShareConfig {
    /// Адрес, на котором слушаем. По умолчанию все интерфейсы IPv4 (Wi-Fi телефона).
    pub bind_address: IpAddr,
    /// TCP-порт; 0 просит систему выбрать свободный (тесты).
    pub port: u16,
    /// Предел одновременных соединений; лишнее получает 503.
    pub max_connections: usize,
    /// Предел размера заголовка запроса в байтах.
    pub max_request_bytes: usize,
    /// Предел одного шага отправки тела в байтах.
    pub send_step_bytes: u64,
    /// Срок простоя соединения между запросами.
    pub idle_timeout: Duration,
    /// Срок на получение заголовка запроса целиком.
    pub request_head_timeout: Duration,
    /// Срок молчания при отправке (клиент не читает).
    pub send_stall_timeout: Duration,
    /// Период проверки заслонки «пока нечего слать».
    pub gate_poll: Duration,
    /// Предельное время остановки сервера.
    pub stop_deadline: Duration,
    /// Время дочитывания запроса перед закрытием после ответа с ошибкой.
    pub close_linger: Duration,
    /// Кому разрешено подключаться.
    pub peer_policy: PeerPolicy,
}

impl Default for LanShareConfig {
    fn default() -> Self {
        Self {
            bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: DEFAULT_PORT,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_request_bytes: DEFAULT_MAX_REQUEST_BYTES,
            send_step_bytes: DEFAULT_SEND_STEP_BYTES,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            request_head_timeout: DEFAULT_REQUEST_HEAD_TIMEOUT,
            send_stall_timeout: DEFAULT_SEND_STALL_TIMEOUT,
            gate_poll: DEFAULT_GATE_POLL,
            stop_deadline: DEFAULT_STOP_DEADLINE,
            close_linger: DEFAULT_CLOSE_LINGER,
            peer_policy: PeerPolicy::PrivateNetworksOnly,
        }
    }
}

impl LanShareConfig {
    /// Проверяет, что настройки можно отдать сокетам: нулевой срок система отвергает ошибкой,
    /// нулевой предел делает сервер бесполезным. Лучше сказать об этом при запуске, чем в бою.
    pub fn validate(&self) -> Result<(), StartError> {
        let checks: [(&'static str, bool); 9] = [
            ("max_connections", self.max_connections == 0),
            ("max_request_bytes", self.max_request_bytes == 0),
            ("send_step_bytes", self.send_step_bytes == 0),
            ("idle_timeout", self.idle_timeout.is_zero()),
            ("request_head_timeout", self.request_head_timeout.is_zero()),
            ("send_stall_timeout", self.send_stall_timeout.is_zero()),
            ("gate_poll", self.gate_poll.is_zero()),
            ("stop_deadline", self.stop_deadline.is_zero()),
            ("close_linger", self.close_linger.is_zero()),
        ];
        for (field, is_invalid) in checks {
            if is_invalid {
                return Err(StartError::InvalidConfig { field });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        assert!(LanShareConfig::default().validate().is_ok());
    }

    #[test]
    fn zero_values_are_rejected_with_field_name() {
        let config = LanShareConfig {
            max_connections: 0,
            ..LanShareConfig::default()
        };
        match config.validate() {
            Err(StartError::InvalidConfig { field }) => assert_eq!(field, "max_connections"),
            other => panic!("ожидалась ошибка настройки, получено {other:?}"),
        }
        let config = LanShareConfig {
            send_stall_timeout: Duration::ZERO,
            ..LanShareConfig::default()
        };
        match config.validate() {
            Err(StartError::InvalidConfig { field }) => assert_eq!(field, "send_stall_timeout"),
            other => panic!("ожидалась ошибка настройки, получено {other:?}"),
        }
    }
}
