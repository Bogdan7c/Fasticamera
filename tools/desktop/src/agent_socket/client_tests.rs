//! Проверки клиента сокета, не требующие запущенной сборки.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use std::os::unix::net::UnixListener;

use super::*;
use crate::test_dirs::ScratchDir;

#[test]
fn relative_snapshot_paths_become_absolute_from_the_client_folder() {
    let cwd = Path::new("/work/here");
    assert_eq!(
        absolutize_snapshot_path("snapshot a.png", cwd),
        "snapshot /work/here/a.png"
    );
    assert_eq!(
        absolutize_snapshot_path("snapshot /abs/a.png", cwd),
        "snapshot /abs/a.png"
    );
    assert_eq!(absolutize_snapshot_path("snapshot", cwd), "snapshot");
    assert_eq!(absolutize_snapshot_path("tap 1 2", cwd), "tap 1 2");
}

#[test]
fn reply_is_ok_follows_the_ok_field_and_treats_garbage_as_failure() {
    assert!(reply_is_ok(r#"{"ok":true}"#));
    assert!(reply_is_ok(r#"{"ok":true,"snapshot":{"width":1}}"#));
    assert!(!reply_is_ok(r#"{"ok":false,"error":"x"}"#));
    assert!(!reply_is_ok("не JSON"));
    assert!(!reply_is_ok(r#"{"fine":true}"#));
}

#[test]
fn explicit_socket_wins_and_a_missing_latest_run_is_explained() {
    let scratch = ScratchDir::new("clnt").expect("временная папка");
    let root = DataRoot::Explicit(scratch.path().to_path_buf());
    assert_eq!(
        resolve_socket(Some(Path::new("/x/y.sock")), &root).unwrap(),
        PathBuf::from("/x/y.sock")
    );
    let error = resolve_socket(None, &root).unwrap_err();
    assert!(matches!(error, ClientError::NoLatestRun { .. }), "{error}");
}

#[test]
fn send_command_exchanges_one_line_with_a_listening_socket() {
    let scratch = ScratchDir::new("clnt-x").expect("временная папка");
    let socket = scratch.path().join("s.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let mut stream = stream;
        stream
            .write_all(format!("{{\"ok\":true,\"echo\":{:?}}}\n", line.trim()).as_bytes())
            .unwrap();
    });

    let reply = send_command(&socket, "  tap 1 2  ").unwrap();

    server.join().unwrap();
    assert_eq!(reply, r#"{"ok":true,"echo":"tap 1 2"}"#);
}

#[test]
fn connecting_to_a_dead_socket_names_the_path() {
    let scratch = ScratchDir::new("clnt-d").expect("временная папка");
    let error = send_command(&scratch.path().join("none.sock"), "journal").unwrap_err();
    assert!(matches!(error, ClientError::Connect { .. }), "{error}");
}
