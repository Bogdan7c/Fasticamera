use super::*;
use crate::test_dirs::ScratchDir;

#[test]
fn stamped_names_become_dates_and_other_names_stay() {
    assert_eq!(date_text("20261220T204443Z"), "20.12.2026 20:44 UTC");
    assert_eq!(date_text("my-scene"), "my-scene");
}

#[test]
fn broken_folder_stays_in_the_list_with_its_reason_and_size() {
    let scratch = ScratchDir::new("lib").unwrap();
    let broken = scratch.path().join("broken");
    std::fs::create_dir(&broken).unwrap();
    std::fs::write(broken.join("junk.bin"), [0u8; 10]).unwrap();

    let rows = scan_scenes(scratch.path()).unwrap();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].size_bytes, Some(10));
    assert!(
        rows[0].summary().starts_with("не открывается: "),
        "{}",
        rows[0].summary()
    );
    assert!(rows[0].report()["broken"].is_string());
}
