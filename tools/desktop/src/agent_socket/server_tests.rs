//! Проверки границ сервера сокета без приложения.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use super::*;

#[test]
fn a_path_that_fits_sockaddr_un_is_accepted_and_one_byte_more_is_refused_with_its_length() {
    let fits = PathBuf::from(format!("/{}", "a".repeat(SOCKET_PATH_LIMIT_BYTES - 1)));
    assert_eq!(fits.as_os_str().len(), SOCKET_PATH_LIMIT_BYTES);
    check_socket_path_length(&fits).unwrap();

    let too_long = PathBuf::from(format!("/{}", "a".repeat(SOCKET_PATH_LIMIT_BYTES)));
    match check_socket_path_length(&too_long).unwrap_err() {
        ServerError::PathTooLong { length, .. } => assert_eq!(length, SOCKET_PATH_LIMIT_BYTES + 1),
        other => panic!("ждали PathTooLong, получили {other}"),
    }
}
