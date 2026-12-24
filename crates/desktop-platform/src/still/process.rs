//! Запуск внешней программы с пределом ожидания.
//!
//! Программа — «служебное железо»: поток снимка ждёт её по-настоящему ВНУТРИ своего хода и в очереди ходов
//! пошагового прогона она не участвует. Поэтому ожидание здесь — обычный канал std с настоящим пределом.

use std::io::{self, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Чем кончился запуск.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) status: ExitStatus,
    /// Всё, что программа написала в поток ошибок.
    pub(crate) stderr: String,
}

/// Почему программа не отработала.
#[derive(Debug)]
pub(crate) enum RunError {
    /// Не запустилась (нет такой программы, нет прав).
    Start(io::Error),
    /// Не уложилась в срок и убита.
    TimedOut,
    /// Сбой ожидания уже запущенной программы.
    Wait(io::Error),
}

/// Запускает `command` и ждёт не дольше `limit`.
pub(crate) fn run_with_limit(command: &mut Command, limit: Duration) -> Result<Finished, RunError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(RunError::Start)?;
    let pipe = child.stderr.take();
    let (sender, receiver) = mpsc::channel();
    // Конец потока ошибок означает, что программа закончила. Читает отдельный поток: так у ожидания есть предел,
    // а переполненная труба не остановит программу.
    let reader = thread::Builder::new()
        .name("fasticamera-heif-enc".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            let read = pipe.map_or(Ok(0), |mut pipe| pipe.read_to_end(&mut bytes));
            // Получатель мог уйти по сроку: тогда текст никому не нужен.
            let _receiver_gone = sender.send(read.map(|_| bytes));
        });
    let answer = match reader {
        Ok(_detached) => receiver.recv_timeout(limit),
        Err(error) => {
            stop(&mut child);
            return Err(RunError::Wait(error));
        }
    };
    match answer {
        Ok(Ok(bytes)) => {
            let status = child.wait().map_err(RunError::Wait)?;
            Ok(Finished {
                status,
                stderr: String::from_utf8_lossy(&bytes).trim().to_owned(),
            })
        }
        Ok(Err(error)) => {
            stop(&mut child);
            Err(RunError::Wait(error))
        }
        Err(_elapsed) => {
            stop(&mut child);
            Err(RunError::TimedOut)
        }
    }
}

/// Убивает программу и забирает её код, чтобы не оставить «зомби».
fn stop(child: &mut std::process::Child) {
    if let Err(error) = child.kill().and_then(|()| child.wait().map(drop)) {
        tracing::warn!(%error, "внешнюю программу не удалось остановить");
    }
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
