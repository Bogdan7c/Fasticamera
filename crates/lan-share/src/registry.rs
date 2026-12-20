//! Реестр открытых соединений: предел числа, принудительное закрытие, ожидание опустения.
//!
//! Владеет одним мьютексом, под которым лежат сразу и «реестр закрыт», и копии сокетов: так
//! соединение, принятое в момент остановки, либо попадает в реестр до закрытия (и будет закрыто
//! вместе со всеми), либо получает отказ. Третьего («проскочило и повисло») нет.

use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Итог попытки принять соединение в реестр.
#[derive(Debug)]
pub(crate) enum Admission {
    /// Принято; слот держит место, пока жив.
    Admitted(ConnectionSlot),
    /// Предел числа соединений исчерпан.
    Full,
    /// Сервер останавливается, новых не берём.
    Closed,
}

#[derive(Debug, Default)]
struct RegistryState {
    next_id: u64,
    closed: bool,
    /// Копии сокетов: чтобы остановка могла закрыть чужое соединение, не зная его поток.
    streams: HashMap<u64, TcpStream>,
}

/// Реестр соединений.
#[derive(Debug)]
pub(crate) struct ConnectionRegistry {
    capacity: usize,
    state: Mutex<RegistryState>,
    changed: Condvar,
}

impl ConnectionRegistry {
    pub(crate) fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            state: Mutex::new(RegistryState::default()),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Пробует принять соединение. Копия сокета нужна, чтобы остановка могла его закрыть.
    pub(crate) fn admit(self: &Arc<Self>, stream: &TcpStream) -> io::Result<Admission> {
        let stream_copy = stream.try_clone()?;
        let mut state = self.lock();
        if state.closed {
            return Ok(Admission::Closed);
        }
        if state.streams.len() >= self.capacity {
            return Ok(Admission::Full);
        }
        let id = state.next_id;
        state.next_id += 1;
        state.streams.insert(id, stream_copy);
        Ok(Admission::Admitted(ConnectionSlot {
            registry: Arc::clone(self),
            id,
        }))
    }

    /// Закрывает реестр для новых соединений и обрывает все открытые: заблокированные в чтении
    /// и отправке потоки просыпаются сразу, а не по сроку.
    pub(crate) fn close_and_shutdown_all(&self) {
        let mut state = self.lock();
        state.closed = true;
        for stream in state.streams.values() {
            // Ошибка здесь означает, что сокет уже закрыт другой стороной: цель достигнута.
            if let Err(error) = stream.shutdown(Shutdown::Both) {
                tracing::trace!(%error, "lan-share: сокет при остановке уже закрыт");
            }
        }
    }

    /// Сколько соединений открыто сейчас.
    pub(crate) fn active(&self) -> usize {
        self.lock().streams.len()
    }

    /// Ждёт, пока открытых соединений станет не больше `limit`. `false` — срок вышел.
    pub(crate) fn wait_until_at_most(&self, limit: usize, timeout: Duration) -> bool {
        let state = self.lock();
        let (state, _result) = self
            .changed
            .wait_timeout_while(state, timeout, |state| state.streams.len() > limit)
            .unwrap_or_else(PoisonError::into_inner);
        state.streams.len() <= limit
    }

    fn release(&self, id: u64) {
        let mut state = self.lock();
        state.streams.remove(&id);
        self.changed.notify_all();
    }
}

/// Место соединения в реестре. Освобождается при уничтожении, в том числе при панике потока.
#[derive(Debug)]
pub(crate) struct ConnectionSlot {
    registry: Arc<ConnectionRegistry>,
    id: u64,
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.registry.release(self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    /// Пара соединённых сокетов на петле: (сторона сервера, сторона клиента).
    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("порт на петле");
        let client = TcpStream::connect(listener.local_addr().expect("адрес")).expect("подключение");
        let (server_side, _) = listener.accept().expect("приём");
        (server_side, client)
    }

    #[test]
    fn capacity_is_enforced_and_slot_release_frees_place() {
        let registry = ConnectionRegistry::new(2);
        let (first, _client_one) = socket_pair();
        let (second, _client_two) = socket_pair();
        let (third, _client_three) = socket_pair();

        let slot_one = match registry.admit(&first).expect("копия сокета") {
            Admission::Admitted(slot) => slot,
            other => panic!("первое соединение должно быть принято, получено {other:?}"),
        };
        let _slot_two = match registry.admit(&second).expect("копия сокета") {
            Admission::Admitted(slot) => slot,
            other => panic!("второе соединение должно быть принято, получено {other:?}"),
        };
        assert_eq!(registry.active(), 2);
        assert!(matches!(registry.admit(&third).expect("копия сокета"), Admission::Full));

        drop(slot_one);
        assert_eq!(registry.active(), 1);
        assert!(matches!(
            registry.admit(&third).expect("копия сокета"),
            Admission::Admitted(_)
        ));
    }

    #[test]
    fn closed_registry_refuses_new_connections_and_shuts_down_open_ones() {
        use std::io::Read;

        let registry = ConnectionRegistry::new(4);
        let (server_side, mut client) = socket_pair();
        let _slot = match registry.admit(&server_side).expect("копия сокета") {
            Admission::Admitted(slot) => slot,
            other => panic!("соединение должно быть принято, получено {other:?}"),
        };

        registry.close_and_shutdown_all();

        // Клиент видит конец потока: сервер оборвал соединение. Срок чтения нужен только на случай
        // поломки: здоровый реестр обрывает сразу, а сломанный иначе повесил бы тест навсегда.
        client
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("срок чтения");
        let mut byte = [0u8; 1];
        assert_eq!(client.read(&mut byte).expect("чтение после обрыва"), 0);
        let (late, _late_client) = socket_pair();
        assert!(matches!(
            registry.admit(&late).expect("копия сокета"),
            Admission::Closed
        ));
    }

    #[test]
    fn wait_until_at_most_wakes_when_slot_is_released() {
        let registry = ConnectionRegistry::new(1);
        let (server_side, _client) = socket_pair();
        let slot = match registry.admit(&server_side).expect("копия сокета") {
            Admission::Admitted(slot) => slot,
            other => panic!("соединение должно быть принято, получено {other:?}"),
        };
        assert!(!registry.wait_until_at_most(0, Duration::from_millis(5)));
        let releaser = std::thread::spawn(move || drop(slot));
        assert!(registry.wait_until_at_most(0, Duration::from_secs(30)));
        releaser.join().expect("поток освобождения завершился");
    }
}
