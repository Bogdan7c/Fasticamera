use camera_contract::ids::CameraId;

use super::{
    CameraNoiseCurve, DeviceIdentity, DeviceNoiseTable, IsoPoint, TableFit, TableInvariantError, TableLookup,
    TableProvenance,
};
use crate::model::ChannelNoise;
use crate::units::QuadPosition;

pub(crate) fn camera(id: &str) -> CameraId {
    CameraId::new(id).unwrap()
}

/// Точка, где канал `i` имеет свои числа: `shot = base·(1 + i/10)`, `read = base_read·(1 + i/10)`.
pub(crate) fn point(iso: u32, shot: f64, read: f64) -> IsoPoint {
    IsoPoint {
        iso,
        channels: std::array::from_fn(|index| {
            let spread = 1.0 + index as f64 / 10.0;
            ChannelNoise {
                shot: shot * spread,
                read: read * spread,
            }
        }),
    }
}

pub(crate) fn provenance() -> TableProvenance {
    TableProvenance {
        tool: "noise-calibrate".to_owned(),
        session: "denoise 03".to_owned(),
        measured_on: "2026-11-30".to_owned(),
        series: vec!["a".to_owned(), "b".to_owned()],
        gate_tolerance: 0.10,
    }
}

pub(crate) fn device() -> DeviceIdentity {
    DeviceIdentity {
        manufacturer: "OnePlus".to_owned(),
        model: "CPH2447".to_owned(),
    }
}

pub(crate) fn sample_table() -> DeviceNoiseTable {
    let curve = CameraNoiseCurve::new(
        camera("2"),
        vec![
            point(100, 1.0e-4, 1.0e-6),
            point(400, 4.0e-4, 16.0e-6),
            point(1600, 16.0e-4, 20.0e-6),
        ],
    )
    .unwrap();
    let other = CameraNoiseCurve::new(camera("0"), vec![point(50, 2.0e-4, 2.0e-6)]).unwrap();
    DeviceNoiseTable::new(device(), provenance(), vec![curve, other]).unwrap()
}

fn found(lookup: TableLookup) -> (crate::NoiseModel, TableFit) {
    match lookup {
        TableLookup::Found { model, fit } => (model, fit),
        other => panic!("ожидалась найденная модель, получено {other:?}"),
    }
}

#[test]
fn iso_at_a_point_returns_exactly_the_point_numbers() {
    let table = sample_table();
    let (model, fit) = found(table.noise_at(&camera("2"), 400));
    assert_eq!(fit, TableFit::ExactPoint { iso: 400 });
    let expected = point(400, 4.0e-4, 16.0e-6);
    for position in QuadPosition::all() {
        assert_eq!(
            model.channel(position),
            expected.channels[position.index()],
            "{position:?}"
        );
    }
}

#[test]
fn iso_between_points_matches_the_hand_calculation_shot_linear_read_log_log() {
    let table = sample_table();
    // ISO 250 между 100 и 400. Канал 0: shot 1e-4 → 4e-4, read 1e-6 → 16e-6.
    let (model, fit) = found(table.noise_at(&camera("2"), 250));
    assert_eq!(
        fit,
        TableFit::Interpolated {
            lower_iso: 100,
            upper_iso: 400
        }
    );
    let channel = model.channel(QuadPosition::of_sample(0, 0));
    // shot линейно: 1e-4 + (4e-4 − 1e-4)·(150/300) = 2,5e-4.
    assert!((channel.shot - 2.5e-4).abs() < 1e-18, "{}", channel.shot);
    // read в лог–лог: доля ln(2,5)/ln(4) = 0,6610…; read = exp(ln 1e-6 + ln(16)·доля) = 1e-6·16^0,661 = 1e-6·6,2.. —
    // считаем отдельно: 16^(ln 2,5 / ln 4) = 2,5^(ln 16 / ln 4) = 2,5² = 6,25 (степенной закон шума чтения).
    assert!((channel.read - 6.25e-6).abs() < 1e-15, "{}", channel.read);
    // Линейная интерполяция по ISO дала бы 1e-6 + 15e-6·0,5 = 8,5e-6 — отличие видно.
    // Канал 3 (spread 1,3) масштабируется своим числом, позиции не перепутаны.
    let last = model.channel(QuadPosition::of_sample(1, 1));
    assert!((last.shot - 2.5e-4 * 1.3).abs() < 1e-18);
    assert!((last.read - 6.25e-6 * 1.3).abs() < 1e-15);
}

#[test]
fn iso_outside_the_camera_range_is_a_distinct_outcome_with_the_range() {
    let table = sample_table();
    assert_eq!(
        table.noise_at(&camera("2"), 99),
        TableLookup::IsoOutsideTable { min: 100, max: 1600 }
    );
    assert_eq!(
        table.noise_at(&camera("2"), 1601),
        TableLookup::IsoOutsideTable { min: 100, max: 1600 }
    );
    // Однособытийная камера: диапазон из одной точки, её собственный ISO — точное совпадение.
    assert_eq!(
        table.noise_at(&camera("0"), 51),
        TableLookup::IsoOutsideTable { min: 50, max: 50 }
    );
    assert!(matches!(
        table.noise_at(&camera("0"), 50),
        TableLookup::Found {
            fit: TableFit::ExactPoint { iso: 50 },
            ..
        }
    ));
}

#[test]
fn unknown_camera_has_its_own_outcome() {
    assert_eq!(
        sample_table().noise_at(&camera("7"), 100),
        TableLookup::CameraNotInTable
    );
}

#[test]
fn read_noise_with_a_zero_end_point_falls_back_to_linear_interpolation() {
    let curve = CameraNoiseCurve::new(camera("2"), vec![point(100, 1.0e-4, 0.0), point(200, 1.0e-4, 2.0e-6)]).unwrap();
    let table = DeviceNoiseTable::new(device(), provenance(), vec![curve]).unwrap();
    let (model, _) = found(table.noise_at(&camera("2"), 150));
    assert!((model.channel(QuadPosition::of_sample(0, 0)).read - 1.0e-6).abs() < 1e-18);
}

#[test]
fn invariants_are_reported_distinctly() {
    let id = camera("2");
    assert_eq!(
        CameraNoiseCurve::new(id.clone(), vec![]),
        Err(TableInvariantError::NoPoints { camera: id.clone() })
    );
    assert_eq!(
        CameraNoiseCurve::new(id.clone(), vec![point(200, 1e-4, 1e-6), point(200, 1e-4, 1e-6)]),
        Err(TableInvariantError::IsoNotIncreasing {
            camera: id.clone(),
            previous: 200,
            next: 200
        })
    );
    let mut negative = point(100, 1e-4, 1e-6);
    negative.channels[2].read = -1e-9;
    assert!(matches!(
        CameraNoiseCurve::new(id.clone(), vec![negative]),
        Err(TableInvariantError::BadCoefficient { iso: 100, .. })
    ));
    let mut zero_shot = point(100, 1e-4, 1e-6);
    zero_shot.channels[3].shot = 0.0;
    assert_eq!(
        CameraNoiseCurve::new(id.clone(), vec![zero_shot]),
        Err(TableInvariantError::ZeroShotNoise {
            camera: id.clone(),
            iso: 100,
            position: QuadPosition::of_sample(1, 1)
        })
    );
    let curve = || CameraNoiseCurve::new(id.clone(), vec![point(100, 1e-4, 1e-6)]).unwrap();
    assert_eq!(
        DeviceNoiseTable::new(device(), provenance(), vec![curve(), curve()]),
        Err(TableInvariantError::DuplicateCamera { camera: id.clone() })
    );
}
