//! Отправка ответа: заголовок, затем тело шагами.
//!
//! Это единственное место, где сервер гонит байты тела. Между шагами он проверяет остановку,
//! считает байты, ждёт «пока нечего слать» и следит, чтобы отправлено было ровно столько,
//! сколько объявлено в `Content-Length`: иначе клиент на keep-alive соединении сбился бы
//! в границах ответов.

use std::io;
use std::net::TcpStream;

use crate::body::{SendStep, StepBudget};
use crate::context::ServerContext;
use crate::gate_wait::{GateWait, wait_for_gate};
use crate::reply::{BodyLength, Reply};
use crate::response_head::{ConnectionMode, write_response_head};

/// Чем кончилась отправка.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Ответ отправлен целиком.
    Complete,
    /// Прервано: сервер останавливается или клиент ушёл во время ожидания.
    Interrupted,
}

/// Отправляет ответ. Ошибка ввода-вывода означает, что соединение надо закрыть.
pub(crate) fn deliver_reply(
    stream: &mut TcpStream,
    reply: Reply,
    mode: ConnectionMode,
    context: &ServerContext,
) -> io::Result<Delivery> {
    let declared_length = reply.length();
    write_response_head(stream, &reply, mode)?;
    let mut body = reply.into_body();
    let budget = StepBudget::new(context.config.send_step_bytes);
    let mut sent_total: u64 = 0;
    loop {
        if context.stop.is_stopping() {
            return Ok(Delivery::Interrupted);
        }
        match body.send_step(stream, budget)? {
            // Шаг без байтов не продвигает тело: ждём так же, как при «пока нечего слать».
            SendStep::Sent(0) | SendStep::NotReady => {
                match wait_for_gate(stream, &context.stop, context.config.gate_poll)? {
                    GateWait::Retry => {}
                    GateWait::PeerClosed | GateWait::Stopping => return Ok(Delivery::Interrupted),
                }
            }
            SendStep::Sent(bytes) => {
                sent_total += bytes;
                context.stats.record_bytes_sent(bytes);
                if let BodyLength::Exact(declared) = declared_length
                    && sent_total > declared
                {
                    return Err(length_mismatch(declared, sent_total));
                }
            }
            SendStep::Finished => {
                if let BodyLength::Exact(declared) = declared_length
                    && sent_total != declared
                {
                    return Err(length_mismatch(declared, sent_total));
                }
                return Ok(Delivery::Complete);
            }
        }
    }
}

fn length_mismatch(declared: u64, sent: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "источник тела отдал {sent} байт при объявленных {declared}: соединение закрывается, чтобы не сбить границы ответов"
        ),
    )
}
