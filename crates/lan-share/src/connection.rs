//! Жизнь одного соединения: чтение запросов, ответы, keep-alive, закрытие.
//!
//! Правило закрытия: слот реестра освобождается ПОСЛЕДНИМ действием потока, уже после закрытия
//! сокета и дочитывания. Поэтому пустой реестр означает «все потоки соединений на выходе», и
//! остановка может спокойно делать `join`. А пока слот жив, остановка видит сокет и может
//! оборвать даже мягкое закрытие (дочитывание).

use std::io::{self, Read};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Instant;

use crate::config::LanShareConfig;
use crate::context::ServerContext;
use crate::delivery::{Delivery, deliver_reply};
use crate::error_code::ErrorCode;
use crate::gate_wait::is_peer_gone;
use crate::head_reader::{HeadOutcome, HeadReader};
use crate::registry::ConnectionSlot;
use crate::reply::Reply;
use crate::request::Request;
use crate::request_parse::parse_request;
use crate::response_head::ConnectionMode;

/// Сколько всего дочитывается из сокета перед закрытием после ответа-ошибки (защита от клиента,
/// который шлёт бесконечный запрос): дальше закрываем как есть.
const LINGER_DRAIN_LIMIT_BYTES: usize = 1024 * 1024;
/// Размер буфера для дочитывания.
const LINGER_CHUNK_BYTES: usize = 4096;

/// Как закончилась работа с соединением: от этого зависит способ закрытия сокета.
#[derive(Debug, PartialEq, Eq)]
enum ConnectionEnd {
    /// Обрыв без разговоров (клиент ушёл, остановка, сбой).
    Abrupt,
    /// После ответа с «Connection: close» или ошибкой: нужно мягкое закрытие, чтобы клиент не потерял ответ.
    AfterReply,
}

/// Поток соединения: обслуживает его до конца и закрывает.
pub(crate) fn run_connection(context: &ServerContext, stream: TcpStream, peer: SocketAddr, slot: ConnectionSlot) {
    let mut stream = stream;
    let end = serve(context, &mut stream, peer);
    match end {
        ConnectionEnd::AfterReply => linger_close(context, &stream),
        ConnectionEnd::Abrupt => {
            if let Err(error) = stream.shutdown(Shutdown::Both) {
                tracing::trace!(%peer, %error, "lan-share: сокет уже закрыт");
            }
        }
    }
    // Последнее действие потока (см. заголовок модуля).
    drop(slot);
}

/// Настраивает принятый сокет: без задержки Нагла и со сроком молчания при отправке.
pub(crate) fn configure_stream(stream: &TcpStream, config: &LanShareConfig) -> io::Result<()> {
    // Ответы маленькие и частые (JSON, заголовки): задержка Нагла склеивала бы их с ожиданием ACK.
    stream.set_nodelay(true)?;
    // Клиент, который не читает, не держит поток вечно: запись, застрявшая дольше срока, обрывается.
    stream.set_write_timeout(Some(config.send_stall_timeout))?;
    Ok(())
}

fn serve(context: &ServerContext, stream: &mut TcpStream, peer: SocketAddr) -> ConnectionEnd {
    if let Err(error) = configure_stream(stream, &context.config) {
        tracing::warn!(%peer, %error, "lan-share: не удалось настроить сокет, соединение закрыто");
        return ConnectionEnd::Abrupt;
    }
    let mut reader = HeadReader::new(context.config.max_request_bytes);
    loop {
        if context.stop.is_stopping() {
            return ConnectionEnd::Abrupt;
        }
        let head = match reader.read_head(stream, context.config.idle_timeout, context.config.request_head_timeout) {
            Ok(HeadOutcome::Head(head)) => head,
            Ok(HeadOutcome::ClosedByPeer) => {
                tracing::debug!(%peer, "lan-share: клиент закрыл соединение");
                return ConnectionEnd::Abrupt;
            }
            Ok(HeadOutcome::IdleTimeout) => {
                tracing::debug!(%peer, "lan-share: соединение закрыто по сроку простоя");
                return ConnectionEnd::Abrupt;
            }
            Ok(HeadOutcome::HeadTimeout) => {
                tracing::info!(%peer, "lan-share: клиент не дослал заголовок запроса в срок, соединение закрыто");
                return ConnectionEnd::Abrupt;
            }
            Ok(HeadOutcome::TooLarge) => {
                tracing::info!(%peer, limit = context.config.max_request_bytes, "lan-share: заголовок запроса длиннее предела");
                let reply =
                    Reply::error(ErrorCode::BadRequest, "заголовок запроса длиннее допустимого").closing_connection();
                return reply_and_end(context, stream, peer, reply);
            }
            Err(error) => {
                log_connection_error(context, peer, "чтение запроса", &error);
                return ConnectionEnd::Abrupt;
            }
        };

        let request = match parse_request(&head, peer) {
            Ok(request) => request,
            Err(error) => {
                tracing::info!(%peer, %error, "lan-share: запрос не разобран");
                let reply = Reply::error(ErrorCode::BadRequest, &error.to_string()).closing_connection();
                return reply_and_end(context, stream, peer, reply);
            }
        };

        let reply = dispatch(context, &request);
        let mode = ConnectionMode::decide(request.wants_keep_alive(), &reply);
        match deliver_reply(stream, reply, mode, context) {
            Ok(Delivery::Complete) if mode == ConnectionMode::KeepAlive => {}
            Ok(Delivery::Complete) => return ConnectionEnd::AfterReply,
            Ok(Delivery::Interrupted) => return ConnectionEnd::Abrupt,
            Err(error) => {
                log_connection_error(context, peer, "отправка ответа", &error);
                return ConnectionEnd::Abrupt;
            }
        }
    }
}

/// Отправляет ответ перед закрытием (всегда `Connection: close`).
fn reply_and_end(context: &ServerContext, stream: &mut TcpStream, peer: SocketAddr, reply: Reply) -> ConnectionEnd {
    match deliver_reply(stream, reply, ConnectionMode::Close, context) {
        Ok(_) => ConnectionEnd::AfterReply,
        Err(error) => {
            log_connection_error(context, peer, "отправка ответа-ошибки", &error);
            ConnectionEnd::Abrupt
        }
    }
}

/// Спрашивает службы по очереди; если ни одна не взяла путь — 404.
fn dispatch(context: &ServerContext, request: &Request) -> Reply {
    context
        .services
        .iter()
        .find_map(|service| service.respond(request))
        .unwrap_or_else(|| Reply::error(ErrorCode::NotFound, "такого пути нет"))
}

/// Пишет в журнал ошибку соединения по её природе: уход клиента — не ошибка сервера.
fn log_connection_error(context: &ServerContext, peer: SocketAddr, stage: &str, error: &io::Error) {
    if context.stop.is_stopping() {
        tracing::trace!(%peer, stage, %error, "lan-share: соединение прервано остановкой сервера");
    } else if is_peer_gone(error) {
        tracing::debug!(%peer, stage, %error, "lan-share: клиент оборвал соединение");
    } else if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) {
        tracing::info!(
            %peer,
            stage,
            stall_timeout = ?context.config.send_stall_timeout,
            "lan-share: клиент молчит дольше срока, соединение закрыто"
        );
    } else {
        tracing::warn!(%peer, stage, %error, "lan-share: ошибка соединения");
    }
}

/// Мягкое закрытие: закрыли свою сторону записи, дочитали остаток запроса клиента (в пределах
/// срока и объёма) и только потом закрываем. Без этого непрочитанный запрос превращает закрытие
/// в RST, и клиент может не увидеть уже отправленный ответ.
fn linger_close(context: &ServerContext, stream: &TcpStream) {
    if let Err(error) = stream.shutdown(Shutdown::Write) {
        tracing::trace!(%error, "lan-share: сокет уже закрыт перед дочитыванием");
        return;
    }
    if context.stop.is_stopping() {
        return;
    }
    let deadline = Instant::now() + context.config.close_linger;
    let mut sink = [0u8; LINGER_CHUNK_BYTES];
    let mut drained = 0usize;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match (&*stream).read(&mut sink) {
            Ok(0) | Err(_) => return,
            Ok(received) => {
                drained += received;
                if drained >= LINGER_DRAIN_LIMIT_BYTES {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::time::Duration;

    use super::*;

    #[test]
    fn accepted_socket_gets_nodelay_and_write_timeout_from_config() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("порт на петле");
        let _client = TcpStream::connect(listener.local_addr().expect("адрес")).expect("подключение");
        let (server_side, _) = listener.accept().expect("приём");
        assert!(!server_side.nodelay().expect("опция читается"));

        let config = LanShareConfig {
            send_stall_timeout: Duration::from_millis(1234),
            ..LanShareConfig::default()
        };
        configure_stream(&server_side, &config).expect("настройка сокета");

        assert!(
            server_side.nodelay().expect("опция читается"),
            "TCP_NODELAY должен быть включён"
        );
        assert_eq!(
            server_side.write_timeout().expect("срок читается"),
            Some(Duration::from_millis(1234))
        );
    }
}
