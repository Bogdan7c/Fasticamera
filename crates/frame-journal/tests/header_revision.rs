#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Ревизия сборки в заголовке журнала (`header.app.revision`, схема 3): пишется, когда известна, иначе поля нет.

mod common;

use common::{TempDir, begin, enable, end, fast_config, read_lines};
use frame_journal::{JournalDirectory, JournalService};

fn header_of(service: &JournalService, file_name: &str) -> serde_json::Value {
    enable(service);
    let path = begin(service, file_name);
    end(service);
    read_lines(&path).remove(0)
}

#[test]
fn the_build_revision_reaches_the_header_next_to_version_and_build_type() {
    let temp = TempDir::new("revision-on");
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path()))
        .unwrap()
        .with_build_revision("0123abcd");

    let header = header_of(&service, "rev.mov");

    assert_eq!(header["schema"], 3);
    assert_eq!(
        header["app"],
        serde_json::json!({"version": "0.1.0", "build_type": "release", "revision": "0123abcd"})
    );
}

#[test]
fn without_a_revision_the_header_app_block_is_unchanged() {
    let temp = TempDir::new("revision-off");
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path())).unwrap();

    let header = header_of(&service, "norev.mov");

    assert_eq!(
        header["app"],
        serde_json::json!({"version": "0.1.0", "build_type": "release"}),
        "поле revision не пишется, когда ревизии нет"
    );
}
