//! Сервер: приём соединений, запуск и ограниченная по времени остановка.
//!
//! Устройство: один поток принимает соединения, на каждое соединение — свой поток (их мало,
//! предел в настройках). Остановка делает четыре вещи: ставит сигнал, закрывает реестр и
//! обрывает все сокеты (заблокированные потоки просыпаются сразу), будит поток приёма
//! запросом к самому себе и ждёт всех, но не дольше `stop_deadline`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::config::LanShareConfig;
use crate::connection::{configure_stream, run_connection};
use crate::context::ServerContext;
use crate::delivery::deliver_reply;
use crate::error::StartError;
use crate::error_code::ErrorCode;
use crate::registry::Admission;
use crate::reply::Reply;
use crate::response_head::ConnectionMode;
use crate::service::LanService;
use crate::stats::ShareStats;

/// Пауза поток приёма после сбоя `accept` (например, кончились дескрипторы), чтобы не крутиться вхолостую.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);

type ConnectionThreads = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// Работающий сервер. Остановка — `stop` или просто уничтожение значения.
pub struct LanShareServer {
    port: u16,
    runtime: Option<Runtime>,
}

/// То, чем владеет запущенный сервер.
struct Runtime {
    context: Arc<ServerContext>,
    wake_address: SocketAddr,
    accept_thread: JoinHandle<()>,
    accept_finished: Receiver<()>,
    connection_threads: ConnectionThreads,
}

impl std::fmt::Debug for LanShareServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LanShareServer")
            .field("port", &self.port)
            .field("running", &self.runtime.is_some())
            .finish()
    }
}

impl LanShareServer {
    /// Занимает порт и запускает приём. Службы спрашиваются в порядке списка.
    pub fn start(config: LanShareConfig, services: Vec<Arc<dyn LanService>>) -> Result<Self, StartError> {
        config.validate()?;
        let listener = TcpListener::bind(SocketAddr::new(config.bind_address, config.port)).map_err(|source| {
            StartError::Bind {
                port: config.port,
                source,
            }
        })?;
        let local_address = listener.local_addr().map_err(StartError::LocalAddress)?;
        let wake_address = wake_address_for(local_address);

        let context = ServerContext::new(config, services);
        let connection_threads: ConnectionThreads = Arc::new(Mutex::new(Vec::new()));
        let (finished_sender, accept_finished) = mpsc::channel();
        let accept_thread = {
            let context = Arc::clone(&context);
            let connection_threads = Arc::clone(&connection_threads);
            thread::Builder::new()
                .name("lan-share-accept".to_string())
                .spawn(move || accept_loop(listener, &context, &connection_threads, &finished_sender))
                .map_err(StartError::SpawnAcceptThread)?
        };
        tracing::info!(port = local_address.port(), "lan-share: раздача запущена");
        Ok(Self {
            port: local_address.port(),
            runtime: Some(Runtime {
                context,
                wake_address,
                accept_thread,
                accept_finished,
                connection_threads,
            }),
        })
    }

    /// Фактический порт (если просили 0 — тот, что выдала система).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Счётчики: соединений сейчас, отдано байт всего и отказы.
    pub fn stats(&self) -> ShareStats {
        match &self.runtime {
            Some(runtime) => runtime.context.stats.snapshot(runtime.context.registry.active()),
            None => ShareStats::default(),
        }
    }

    /// Ждёт, пока открытых соединений станет не больше `limit`. `false` — срок вышел.
    /// Нужна приложению («все клиенты ушли») и тестам (событие вместо пауз).
    pub fn wait_until_connections_at_most(&self, limit: usize, timeout: Duration) -> bool {
        match &self.runtime {
            Some(runtime) => runtime.context.registry.wait_until_at_most(limit, timeout),
            None => true,
        }
    }

    /// Останавливает сервер: порт закрыт, соединения оборваны, потоки дождались — всё в пределах
    /// `stop_deadline`. То же делает `Drop`.
    pub fn stop(self) {
        drop(self);
    }

    fn shutdown(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        runtime.stop_within_deadline();
        tracing::info!(port = self.port, "lan-share: раздача остановлена");
    }
}

impl Drop for LanShareServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Runtime {
    fn stop_within_deadline(self) {
        let context = &self.context;
        let deadline = Instant::now() + context.config.stop_deadline;
        let time_left = || deadline.saturating_duration_since(Instant::now());

        context.stop.request_stop();
        // Реестр закрывается под одним замком с копиями сокетов: опоздавшее соединение получит отказ.
        context.registry.close_and_shutdown_all();
        wake_accept_thread(self.wake_address, time_left());

        match self.accept_finished.recv_timeout(time_left()) {
            // Сигнал — последнее, что делает поток приёма: ждём его выхода по-настоящему.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => join_thread(self.accept_thread),
            Err(RecvTimeoutError::Timeout) => {
                tracing::warn!("lan-share: поток приёма не завершился в срок остановки, порт может остаться занятым");
            }
        }
        let handles = std::mem::take(&mut *self.connection_threads.lock().unwrap_or_else(PoisonError::into_inner));
        // Слот реестра освобождается последним действием потока соединения, так что пустой реестр
        // означает «все потоки на выходе»: их можно ждать через join без риска зависнуть.
        if context.registry.wait_until_at_most(0, time_left()) {
            for handle in handles {
                join_thread(handle);
            }
        } else {
            tracing::warn!("lan-share: не все соединения закрылись в срок остановки, зависшие потоки отпущены");
            for handle in handles.into_iter().filter(JoinHandle::is_finished) {
                join_thread(handle);
            }
        }
    }
}

/// Адрес, по которому поток приёма будят: «все интерфейсы» превращаются в петлю.
fn wake_address_for(local_address: SocketAddr) -> SocketAddr {
    let ip = match local_address.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    };
    SocketAddr::new(ip, local_address.port())
}

/// Будит поток, заблокированный в `accept`: соединением к самому себе.
fn wake_accept_thread(address: SocketAddr, timeout: Duration) {
    if let Err(error) = TcpStream::connect_timeout(&address, timeout.max(Duration::from_millis(1))) {
        tracing::warn!(%error, "lan-share: не удалось разбудить поток приёма при остановке");
    }
}

/// Ждёт выхода потока, который уже отдал свой последний сигнал, и забирает его итог.
fn join_thread(handle: JoinHandle<()>) {
    if handle.join().is_err() {
        tracing::error!("lan-share: поток сервера завершился паникой");
    }
}

fn accept_loop(
    listener: TcpListener,
    context: &Arc<ServerContext>,
    connection_threads: &ConnectionThreads,
    finished: &Sender<()>,
) {
    loop {
        match listener.accept() {
            Ok((stream, peer)) => {
                if context.stop.is_stopping() {
                    break;
                }
                handle_incoming(context, connection_threads, stream, peer);
            }
            Err(error) => {
                if context.stop.is_stopping() {
                    break;
                }
                tracing::warn!(%error, "lan-share: сбой приёма соединения");
                if context.stop.wait(ACCEPT_ERROR_PAUSE) {
                    break;
                }
            }
        }
    }
    // Порт закрывается здесь, до сигнала «закончил»: остановка не вернётся при открытом порту.
    drop(listener);
    // Получатель мог уже уйти (срок остановки вышел): это не ошибка.
    let _ = finished.send(());
}

/// Решает судьбу нового соединения: чужой адрес, предел, остановка или запуск потока.
fn handle_incoming(
    context: &Arc<ServerContext>,
    connection_threads: &ConnectionThreads,
    stream: TcpStream,
    peer: SocketAddr,
) {
    if !context.config.peer_policy.allows(peer.ip()) {
        context.stats.record_rejected_peer();
        tracing::warn!(%peer, "lan-share: соединение с чужого адреса закрыто");
        return;
    }
    match context.registry.admit(&stream) {
        Ok(Admission::Admitted(slot)) => {
            context.stats.record_accepted();
            let worker_context = Arc::clone(context);
            let spawned = thread::Builder::new()
                .name("lan-share-conn".to_string())
                .spawn(move || {
                    run_connection(&worker_context, stream, peer, slot);
                });
            match spawned {
                Ok(handle) => remember_thread(connection_threads, handle),
                // Замыкание вместе со слотом и сокетом уничтожено: место освобождено, сокет закрыт.
                Err(error) => tracing::error!(%peer, %error, "lan-share: не удалось запустить поток соединения"),
            }
        }
        Ok(Admission::Full) => {
            context.stats.record_rejected_connection();
            tracing::info!(%peer, "lan-share: соединений слишком много, клиенту отвечено 503");
            reject_busy(context, stream, peer);
        }
        Ok(Admission::Closed) => {}
        Err(error) => tracing::warn!(%peer, %error, "lan-share: не удалось взять соединение в реестр"),
    }
}

/// Запоминает поток соединения и заодно убирает из списка уже закончившиеся.
fn remember_thread(connection_threads: &ConnectionThreads, handle: JoinHandle<()>) {
    let mut threads = connection_threads.lock().unwrap_or_else(PoisonError::into_inner);
    let (finished, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *threads)
        .into_iter()
        .partition(JoinHandle::is_finished);
    *threads = running;
    threads.push(handle);
    drop(threads);
    for finished_handle in finished {
        if finished_handle.join().is_err() {
            tracing::error!("lan-share: поток соединения завершился паникой");
        }
    }
}

/// Отвечает лишнему клиенту 503 прямо в потоке приёма: ответ крошечный и в пустой буфер сокета.
fn reject_busy(context: &ServerContext, mut stream: TcpStream, peer: SocketAddr) {
    if let Err(error) = configure_stream(&stream, &context.config) {
        tracing::debug!(%peer, %error, "lan-share: сокет отказа не настроен");
        return;
    }
    let reply = Reply::error(
        ErrorCode::TooManyConnections,
        "все места для соединений заняты, повторите позже",
    )
    .closing_connection();
    if let Err(error) = deliver_reply(&mut stream, reply, ConnectionMode::Close, context) {
        tracing::debug!(%peer, %error, "lan-share: ответ 503 не доставлен");
    }
}
