//! Игнорирование `SIGPIPE` на время раздачи.
//!
//! Раздача отдаёт файлы через `sendfile` (`std::io::copy` на Linux и Android), а он не принимает флага
//! `MSG_NOSIGNAL`: запись в сокет, который клиент уже закрыл, поднимает `SIGPIPE`, и по умолчанию система убивает
//! процесс. Обычный бинарь Rust отключает сигнал на старте рантайма, а в `cdylib` приложения рантайма Rust нет.
//! Документация Android не гарантирует, что процесс приложения игнорирует `SIGPIPE` (среда выполнения лишь блокирует
//! его в своих потоках, а маска сигналов относится к потоку), поэтому владелец раздачи ставит игнорирование сам и
//! явно, перед первым запуском сервера. Обрыв клиента посреди файла тогда даёт обычную ошибку записи `EPIPE`.

use std::io;
use std::sync::OnceLock;

/// Итог первой попытки: ставится один раз на процесс, повтор возвращает тот же итог.
static IGNORED: OnceLock<Result<(), String>> = OnceLock::new();

/// Игнорирует `SIGPIPE` во всём процессе (идемпотентно). Ошибка системы возвращается, а не глотается: без
/// игнорирования раздача может убить приложение первым же оборвавшимся клиентом.
pub(super) fn ensure_sigpipe_ignored() -> io::Result<()> {
    IGNORED
        .get_or_init(|| set_sigpipe_disposition_to_ignore().map_err(|error| error.to_string()))
        .clone()
        .map_err(io::Error::other)
}

fn set_sigpipe_disposition_to_ignore() -> io::Result<()> {
    // SAFETY: `signal` с `SIG_IGN` не ставит обработчика (нет кода, который мог бы выполниться в сигнале);
    // вызов только меняет реакцию процесса на `SIGPIPE`, указатели не передаются.
    let previous = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    if previous == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Игнорируется ли сейчас `SIGPIPE` процессом (для проверки в тестах и в журнале).
pub fn sigpipe_is_ignored() -> io::Result<bool> {
    // SAFETY: `sigaction` со вторым аргументом `NULL` только читает текущую реакцию в переданную структуру;
    // структура нулевая и живёт на стеке на время вызова.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    let status = unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut current) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(current.sa_sigaction == libc::SIG_IGN)
}
