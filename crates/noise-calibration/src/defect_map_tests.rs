//! Тесты выбора карты дефектов: точная ничья по ISO, свои серии, несовпадение геометрии.

use super::*;

fn geometry(width: u32) -> PlaneGeometry {
    PlaneGeometry {
        left: 0,
        top: 0,
        width,
        height: 4,
    }
}

fn entry(series_id: &str, iso: u32, width: u32) -> DefectMapEntry {
    DefectMapEntry {
        camera: "2".to_owned(),
        iso,
        series_id: series_id.to_owned(),
        region_name: "center".to_owned(),
        geometry: geometry(width),
        flags: vec![false; (width * 4) as usize],
    }
}

fn maps(entries: Vec<DefectMapEntry>) -> DefectMaps {
    DefectMaps { entries }
}

#[test]
fn iso_100_and_400_are_equally_far_from_200_and_the_higher_one_wins() {
    // Порядок в списке не должен влиять на итог.
    for entries in [
        vec![entry("low", 100, 4), entry("high", 400, 4)],
        vec![entry("high", 400, 4), entry("low", 100, 4)],
    ] {
        let set = maps(entries);
        let found = set.lookup("2", 200, "flat", "center", geometry(4)).unwrap().unwrap();
        assert_eq!(
            found.source,
            DefectMapSource::NearestIso {
                iso: 400,
                from_series: "high".to_owned()
            }
        );
    }
}

#[test]
fn nearer_iso_beats_farther_even_when_lower_and_own_series_beats_same_iso_neighbour() {
    let set = maps(vec![entry("low", 800, 4), entry("high", 6400, 4)]);
    let found = set.lookup("2", 1600, "flat", "center", geometry(4)).unwrap().unwrap();
    assert_eq!(
        found.source,
        DefectMapSource::NearestIso {
            iso: 800,
            from_series: "low".to_owned()
        }
    );
    let set = maps(vec![entry("other", 800, 4), entry("mine", 800, 4)]);
    let own = set.lookup("2", 800, "mine", "center", geometry(4)).unwrap().unwrap();
    assert_eq!(own.source, DefectMapSource::OwnSeries);
}

#[test]
fn different_geometry_is_an_error_and_unknown_region_is_no_map() {
    let set = maps(vec![entry("dark", 800, 8)]);
    assert!(matches!(
        set.lookup("2", 800, "flat", "center", geometry(4)),
        Err(CalibrationError::DefectMapGeometry { .. })
    ));
    assert!(set.lookup("2", 800, "flat", "corner", geometry(4)).unwrap().is_none());
    assert!(set.lookup("3", 800, "flat", "center", geometry(4)).unwrap().is_none());
}
