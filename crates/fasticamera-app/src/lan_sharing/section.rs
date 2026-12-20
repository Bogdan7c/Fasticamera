//! Секция запуска `lan_share` конфига нативной части: порт, пределы сервера и закреп «раздача включена при запуске».
//!
//! Все числа сервера живут в `lan_share::LanShareConfig` (умолчания там же); здесь только переопределения, которые
//! можно прислать из конфига запуска. Нет поля — берётся умолчание сервера, а не число, зашитое в приложение.
//! Закреп `start` не пишется в `settings.json`: раздача живёт до закрытия приложения.

use std::net::Ipv4Addr;
use std::time::Duration;

use lan_share::{LanShareConfig, StartError};
use serde::Deserialize;
use thiserror::Error;

/// Как часто искать Wi-Fi, пока его нет, и проверять, не сменился ли адрес (мс). Редкая проверка: адрес меняется
/// раз в часы, а поток владельца раздачи не должен греть процессор.
pub const DEFAULT_NETWORK_CHECK_MS: u64 = 3_000;
/// Сколько пауза приложения ждёт закрытия порта (мс): система замораживает процесс вскоре после паузы, порт обязан
/// закрыться раньше. Обычно закрытие занимает миллисекунды; если срок вышел, остановка идёт в фоне и это в логе.
pub const DEFAULT_PAUSE_CLOSE_WAIT_MS: u64 = 2_000;

/// Закреп запуска «раздача включена»: приёмка и работа без касаний по экрану (`share_scenes on|off`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SharingStartPin {
    /// Раздача включается при запуске, тумблер на экране показывает «включено».
    On,
    /// Раздача не включается (это и так умолчание; закреп нужен приёмке для явности).
    Off,
}

/// Секция `lan_share` конфига запуска.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LanShareSection {
    /// Закреп запуска; нет — раздача выключена до касания тумблера.
    pub start: Option<SharingStartPin>,
    /// Имя пакета приложения для ответа `/v1/info` (debug-сборка имеет суффикс `.debug`): его присылает Kotlin.
    pub package: Option<String>,
    /// TCP-порт (умолчание сервера — 47110).
    pub port: Option<u16>,
    /// Предел одновременных соединений.
    pub max_connections: Option<usize>,
    /// Предел заголовка запроса, байт.
    pub max_request_bytes: Option<usize>,
    /// Шаг отдачи файла, байт.
    pub send_step_bytes: Option<u64>,
    /// Простой между запросами, мс.
    pub idle_timeout_ms: Option<u64>,
    /// Срок на заголовок запроса, мс.
    pub request_head_timeout_ms: Option<u64>,
    /// Срок молчания клиента при отправке, мс.
    pub send_stall_timeout_ms: Option<u64>,
    /// Период проверки «пока нечего слать», мс.
    pub gate_poll_ms: Option<u64>,
    /// Предельное время остановки сервера, мс.
    pub stop_deadline_ms: Option<u64>,
    /// Время дочитывания запроса перед закрытием, мс.
    pub close_linger_ms: Option<u64>,
    /// Период проверки адреса Wi-Fi, мс (умолчание — [`DEFAULT_NETWORK_CHECK_MS`]).
    pub network_check_ms: Option<u64>,
    /// Сколько пауза приложения ждёт закрытия порта, мс (умолчание — [`DEFAULT_PAUSE_CLOSE_WAIT_MS`]).
    pub pause_close_wait_ms: Option<u64>,
}

/// Секция не годится.
#[derive(Debug, Error)]
pub enum LanShareSectionError {
    /// Число сервера не прошло проверку сервера (ноль там, где ноль бессмыслен).
    #[error("lan_share: {0}")]
    Server(#[from] StartError),
    /// Срок самого владельца раздачи равен нулю.
    #[error("lan_share.{field}: ноль недопустим")]
    ZeroDuration {
        /// Имя поля.
        field: &'static str,
    },
    /// Имя пакета пустое.
    #[error("lan_share.package: пустая строка")]
    BlankPackage,
}

/// Готовые настройки владельца раздачи: сервер и два собственных срока.
#[derive(Debug, Clone)]
pub struct SharingSettings {
    /// Настройки сервера (адрес приёма — все интерфейсы IPv4).
    pub server: LanShareConfig,
    /// Период проверки адреса Wi-Fi.
    pub network_check: Duration,
    /// Сколько пауза приложения ждёт закрытия порта.
    pub pause_close_wait: Duration,
}

impl LanShareSection {
    /// Проверка при `initialize`: неверное число — отказ с именем поля, а не молчаливое умолчание.
    pub fn validate(&self) -> Result<(), LanShareSectionError> {
        self.settings().map(|_| ())
    }

    /// Настройки владельца раздачи: умолчания сервера, поверх них то, что прислал конфиг.
    pub fn settings(&self) -> Result<SharingSettings, LanShareSectionError> {
        if self.package.as_deref().is_some_and(|name| name.trim().is_empty()) {
            return Err(LanShareSectionError::BlankPackage);
        }
        let defaults = LanShareConfig::default();
        let server = LanShareConfig {
            bind_address: Ipv4Addr::UNSPECIFIED.into(),
            port: self.port.unwrap_or(defaults.port),
            max_connections: self.max_connections.unwrap_or(defaults.max_connections),
            max_request_bytes: self.max_request_bytes.unwrap_or(defaults.max_request_bytes),
            send_step_bytes: self.send_step_bytes.unwrap_or(defaults.send_step_bytes),
            idle_timeout: millis_or(self.idle_timeout_ms, defaults.idle_timeout),
            request_head_timeout: millis_or(self.request_head_timeout_ms, defaults.request_head_timeout),
            send_stall_timeout: millis_or(self.send_stall_timeout_ms, defaults.send_stall_timeout),
            gate_poll: millis_or(self.gate_poll_ms, defaults.gate_poll),
            stop_deadline: millis_or(self.stop_deadline_ms, defaults.stop_deadline),
            close_linger: millis_or(self.close_linger_ms, defaults.close_linger),
            ..defaults
        };
        server.validate()?;
        let network_check = millis_or(self.network_check_ms, Duration::from_millis(DEFAULT_NETWORK_CHECK_MS));
        let pause_close_wait = millis_or(
            self.pause_close_wait_ms,
            Duration::from_millis(DEFAULT_PAUSE_CLOSE_WAIT_MS),
        );
        for (field, duration) in [
            ("network_check_ms", network_check),
            ("pause_close_wait_ms", pause_close_wait),
        ] {
            if duration.is_zero() {
                return Err(LanShareSectionError::ZeroDuration { field });
            }
        }
        Ok(SharingSettings {
            server,
            network_check,
            pause_close_wait,
        })
    }
}

fn millis_or(value: Option<u64>, default: Duration) -> Duration {
    value.map_or(default, Duration::from_millis)
}

#[cfg(test)]
#[path = "section_tests.rs"]
mod tests;
