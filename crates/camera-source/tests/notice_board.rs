//! Доска пометок: пометка — состояние, а не поток событий.
#![cfg(not(target_os = "android"))]

use camera_source::notice::NoticeChange;
use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind};

fn frame_rate(text: &str) -> Notice {
    Notice {
        key: NoticeKey::new("frame_rate"),
        kind: NoticeKind::NotFulfilled,
        text: text.to_owned(),
    }
}

#[test]
fn repeated_request_keeps_one_line_and_reports_no_change() {
    let board = NoticeBoard::default();
    assert_eq!(board.raise(frame_rate("просили 60, в сцене 30")), NoticeChange::Changed);
    assert_eq!(
        board.raise(frame_rate("просили 60, в сцене 30")),
        NoticeChange::Unchanged
    );
    assert_eq!(board.snapshot(), vec![frame_rate("просили 60, в сцене 30")]);
}

#[test]
fn new_text_replaces_the_line_and_clones_share_the_board() {
    let board = NoticeBoard::default();
    let panel = board.clone();
    board.raise(frame_rate("просили 60, в сцене 30"));
    assert_eq!(board.raise(frame_rate("просили 24, в сцене 30")), NoticeChange::Changed);
    assert_eq!(panel.snapshot(), vec![frame_rate("просили 24, в сцене 30")]);
}

#[test]
fn fulfilled_request_removes_only_its_own_line() {
    let board = NoticeBoard::default();
    let flash = Notice {
        key: NoticeKey::new("flash"),
        kind: NoticeKind::Unavailable,
        text: "кадров со вспышкой нет".to_owned(),
    };
    board.raise(frame_rate("просили 60, в сцене 30"));
    board.raise(flash.clone());
    assert_eq!(board.clear(&NoticeKey::new("frame_rate")), NoticeChange::Changed);
    assert_eq!(board.clear(&NoticeKey::new("frame_rate")), NoticeChange::Unchanged);
    assert_eq!(board.snapshot(), vec![flash]);
}
