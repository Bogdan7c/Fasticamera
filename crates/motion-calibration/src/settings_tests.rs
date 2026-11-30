use super::*;

#[test]
fn scan_range_parses_and_lists_candidates_inclusively() {
    let range = ClockScanRange::parse("-2:2:0.5").unwrap();
    let candidates = range.candidates_ms();
    assert_eq!(candidates.len(), 9);
    assert_eq!((candidates[0], candidates[8]), (-2.0, 2.0));
    assert_eq!(range.max_abs_ms(), 2.0);
}

#[test]
fn scan_range_rejects_nonsense() {
    for bad in ["", "1:2", "1:2:0", "5:1:1", "a:b:c", "1:2:3:4", "-1:1:-0.5", "0:inf:1"] {
        assert_eq!(ClockScanRange::parse(bad), None, "{bad}");
    }
}

#[test]
fn defaults_cover_the_documented_scan() {
    let default_candidates = ClockScanRange::default().candidates_ms();
    assert_eq!(default_candidates.len(), 81);
    assert_eq!(default_candidates[40], 0.0);
}
