//! Ожидание, пока источник тела снова будет готов (`SendStep::NotReady`).
//!
//! Пока служба говорит «пока нечего слать» (идёт съёмка), соединение живо, но молчит. Чтобы
//! клиент, который за это время ушёл, не держал место в реестре минутами, ожидание сочетается
//! с наблюдением за сокетом: закрытие клиентом замечается сразу, остановка сервера — тоже.

use std::io;
use std::net::TcpStream;
use std::time::Duration;

use crate::stop_signal::StopSignal;

/// Чем кончилось ожидание.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GateWait {
    /// Прошёл период проверки: спросите источник снова.
    Retry,
    /// Клиент закрыл соединение.
    PeerClosed,
    /// Сервер останавливается.
    Stopping,
}

/// Ждёт не дольше `poll`: до закрытия клиентом, остановки сервера или конца периода.
///
/// Клиент, который закрыл только свою сторону записи (`shutdown(Write)`) и ждёт ответ, здесь
/// считается ушедшим: HTTP-клиенты (curl, requests) так не делают, а терять место из-за ушедших —
/// хуже. Это записано в PROTOCOL.md.
pub(crate) fn wait_for_gate(stream: &TcpStream, stop: &StopSignal, poll: Duration) -> io::Result<GateWait> {
    if stop.is_stopping() {
        return Ok(GateWait::Stopping);
    }
    stream.set_read_timeout(Some(poll))?;
    let mut probe = [0u8; 1];
    match stream.peek(&mut probe) {
        // Остановка закрывает сокет снаружи: тогда peek тоже вернёт 0, но причина — остановка.
        Ok(0) => Ok(if stop.is_stopping() {
            GateWait::Stopping
        } else {
            GateWait::PeerClosed
        }),
        // Клиент прислал следующий запрос заранее: читать его рано, а крутить цикл вхолостую нельзя.
        Ok(_) => Ok(if stop.wait(poll) {
            GateWait::Stopping
        } else {
            GateWait::Retry
        }),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(GateWait::Retry)
        }
        Err(error) if is_peer_gone(&error) => Ok(if stop.is_stopping() {
            GateWait::Stopping
        } else {
            GateWait::PeerClosed
        }),
        Err(error) => Err(error),
    }
}

/// Ошибки, которыми система сообщает, что клиент ушёл. Это не сбой сервера.
pub(crate) fn is_peer_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::time::Instant;

    use super::*;

    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("порт на петле");
        let client = TcpStream::connect(listener.local_addr().expect("адрес")).expect("подключение");
        let (server_side, _) = listener.accept().expect("приём");
        (server_side, client)
    }

    #[test]
    fn quiet_client_means_retry_after_poll() {
        let (server_side, _client) = socket_pair();
        let stop = StopSignal::new();
        let outcome = wait_for_gate(&server_side, &stop, Duration::from_millis(20)).expect("ожидание");
        assert_eq!(outcome, GateWait::Retry);
    }

    #[test]
    fn closed_client_is_noticed_before_the_poll_runs_out() {
        let (server_side, client) = socket_pair();
        let stop = StopSignal::new();
        drop(client);
        let started = Instant::now();
        let outcome = wait_for_gate(&server_side, &stop, Duration::from_secs(30)).expect("ожидание");
        assert_eq!(outcome, GateWait::PeerClosed);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn pipelined_data_does_not_spin_and_stop_wins() {
        let (server_side, mut client) = socket_pair();
        client.write_all(b"GET / HTTP/1.1\r\n\r\n").expect("запись");
        let stop = StopSignal::new();
        assert_eq!(
            wait_for_gate(&server_side, &stop, Duration::from_millis(20)).expect("ожидание"),
            GateWait::Retry
        );
        stop.request_stop();
        assert_eq!(
            wait_for_gate(&server_side, &stop, Duration::from_secs(30)).expect("ожидание"),
            GateWait::Stopping
        );
    }
}
