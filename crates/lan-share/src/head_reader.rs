//! Чтение заголовка запроса из сокета с пределом размера и сроками.
//!
//! Читает до пустой строки; всё, что пришло после неё (следующий запрос, посланный заранее),
//! остаётся в буфере для следующего вызова. Три предела: размер, срок простоя до первого байта,
//! срок на весь заголовок после первого байта (против клиента, который шлёт по байту в минуту).

use std::io::{self, Read};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Читаем сокет порциями: заголовок протокола v1 редко длиннее сотни байт.
const READ_CHUNK_BYTES: usize = 4096;
/// Конец заголовка HTTP.
const HEAD_TERMINATOR: &[u8] = b"\r\n\r\n";

/// Чем кончилась попытка прочитать заголовок.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeadOutcome {
    /// Заголовок получен целиком (вместе с пустой строкой).
    Head(Vec<u8>),
    /// Клиент закрыл соединение (между запросами или посреди заголовка).
    ClosedByPeer,
    /// Клиент молчал дольше срока простоя.
    IdleTimeout,
    /// Клиент начал заголовок, но не дослал его в срок.
    HeadTimeout,
    /// Заголовок длиннее предела.
    TooLarge,
}

/// Читатель заголовков одного соединения; хранит недочитанный остаток между запросами.
#[derive(Debug)]
pub(crate) struct HeadReader {
    buffer: Vec<u8>,
    max_bytes: usize,
}

impl HeadReader {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            max_bytes,
        }
    }

    /// Читает следующий заголовок. `idle_timeout` — сколько ждать первого байта,
    /// `head_timeout` — сколько даётся на заголовок после него.
    pub(crate) fn read_head(
        &mut self,
        stream: &TcpStream,
        idle_timeout: Duration,
        head_timeout: Duration,
    ) -> io::Result<HeadOutcome> {
        // Если в буфере уже лежит начало следующего запроса, срок на заголовок идёт с этого момента.
        let mut head_deadline = (!self.buffer.is_empty()).then(|| Instant::now() + head_timeout);
        loop {
            if let Some(outcome) = self.take_head_or_reject() {
                return Ok(outcome);
            }
            let wait = match head_deadline {
                None => idle_timeout,
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(HeadOutcome::HeadTimeout);
                    }
                    left
                }
            };
            stream.set_read_timeout(Some(wait))?;
            let mut chunk = [0u8; READ_CHUNK_BYTES];
            match (&*stream).read(&mut chunk) {
                Ok(0) => return Ok(HeadOutcome::ClosedByPeer),
                Ok(received) => {
                    self.buffer.extend_from_slice(&chunk[..received]);
                    head_deadline.get_or_insert_with(|| Instant::now() + head_timeout);
                }
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    return Ok(if head_deadline.is_none() {
                        HeadOutcome::IdleTimeout
                    } else {
                        HeadOutcome::HeadTimeout
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Достаёт готовый заголовок из буфера или решает, что он уже не уложится в предел.
    fn take_head_or_reject(&mut self) -> Option<HeadOutcome> {
        match find_head_end(&self.buffer) {
            Some(end) if end > self.max_bytes => Some(HeadOutcome::TooLarge),
            Some(end) => {
                let rest = self.buffer.split_off(end);
                let head = std::mem::replace(&mut self.buffer, rest);
                Some(HeadOutcome::Head(head))
            }
            // Нет конца заголовка, а предел уже набран: больше он не станет допустимым.
            None if self.buffer.len() >= self.max_bytes => Some(HeadOutcome::TooLarge),
            None => None,
        }
    }
}

/// Позиция сразу после «\r\n\r\n», если заголовок уже целиком в буфере.
fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(HEAD_TERMINATOR.len())
        .position(|window| window == HEAD_TERMINATOR)
        .map(|start| start + HEAD_TERMINATOR.len())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("порт на петле");
        let client = TcpStream::connect(listener.local_addr().expect("адрес")).expect("подключение");
        let (server_side, _) = listener.accept().expect("приём");
        (server_side, client)
    }

    #[test]
    fn pipelined_second_request_stays_in_buffer() {
        let (server_side, mut client) = socket_pair();
        client
            .write_all(b"GET /a HTTP/1.1\r\n\r\nGET /b HTTP/1.1\r\n\r\n")
            .expect("запись");
        let mut reader = HeadReader::new(1024);
        let first = reader.read_head(&server_side, LONG, LONG).expect("чтение");
        assert_eq!(first, HeadOutcome::Head(b"GET /a HTTP/1.1\r\n\r\n".to_vec()));
        let second = reader.read_head(&server_side, LONG, LONG).expect("чтение");
        assert_eq!(second, HeadOutcome::Head(b"GET /b HTTP/1.1\r\n\r\n".to_vec()));
    }

    #[test]
    fn head_split_across_writes_is_assembled() {
        let (server_side, mut client) = socket_pair();
        let writer = std::thread::spawn(move || {
            client.write_all(b"GET /a HT").expect("запись");
            client.flush().expect("flush");
            client.write_all(b"TP/1.1\r\n\r\n").expect("запись");
            client
        });
        let mut reader = HeadReader::new(1024);
        let outcome = reader.read_head(&server_side, LONG, LONG).expect("чтение");
        assert_eq!(outcome, HeadOutcome::Head(b"GET /a HTTP/1.1\r\n\r\n".to_vec()));
        writer.join().expect("поток записи завершился");
    }

    #[test]
    fn oversized_head_is_rejected_even_without_terminator() {
        let (server_side, mut client) = socket_pair();
        client.write_all(&vec![b'a'; 5000]).expect("запись");
        let mut reader = HeadReader::new(1024);
        assert_eq!(
            reader.read_head(&server_side, LONG, LONG).expect("чтение"),
            HeadOutcome::TooLarge
        );
    }

    #[test]
    fn closed_client_idle_and_stalled_head_are_told_apart() {
        let (server_side, client) = socket_pair();
        let mut reader = HeadReader::new(1024);
        // Тишина: срок простоя.
        let outcome = reader
            .read_head(&server_side, Duration::from_millis(30), LONG)
            .expect("чтение");
        assert_eq!(outcome, HeadOutcome::IdleTimeout);
        // Начатый и не законченный заголовок: срок на заголовок.
        let mut client = client;
        client.write_all(b"GET /a").expect("запись");
        let outcome = reader
            .read_head(&server_side, LONG, Duration::from_millis(30))
            .expect("чтение");
        assert_eq!(outcome, HeadOutcome::HeadTimeout);
        // Закрытие клиентом.
        drop(client);
        let outcome = reader.read_head(&server_side, LONG, LONG).expect("чтение");
        assert_eq!(outcome, HeadOutcome::ClosedByPeer);
    }
}
