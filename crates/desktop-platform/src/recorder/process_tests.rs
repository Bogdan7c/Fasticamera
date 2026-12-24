use super::{STDERR_TAIL_BYTES, readable_tail};

#[test]
fn the_reason_from_ffmpeg_is_the_same_text_whatever_addresses_the_run_had() {
    let run = |address: &str| {
        readable_tail(format!("[vf#0:0 @ {address}] No filtered frames\n\n[hevc_vaapi @ {address}] bad\n").as_bytes())
    };
    assert_eq!(run("0x5572fb727bc0"), "[vf#0:0] No filtered frames | [hevc_vaapi] bad");
    assert_eq!(run("0x5572fb727bc0"), run("0x7f00aa"));
    assert_eq!(readable_tail(b""), "stderr пуст");
}

#[test]
fn a_full_tail_drops_its_cut_first_line() {
    // Хвост заполнен до предела: первая строка обрезана посреди адреса и в причину не идёт.
    let mut tail = b"72fb727bc0] half a line\n".to_vec();
    tail.resize(STDERR_TAIL_BYTES - 6, b' ');
    tail.extend_from_slice(b"\nwhole");
    assert_eq!(readable_tail(&tail), "whole");
}
