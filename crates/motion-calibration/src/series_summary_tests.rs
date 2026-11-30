use super::*;
use crate::pair_record::{GyroMeasure, GyroSide, ImageMeasure, ImageSide, ProductPathImage, ProductSide};
use crate::probes::{FrameWindow, ProbeLayout, ProbeShifts};
use camera_motion::TargetToReference;

fn layout() -> ProbeLayout {
    ProbeLayout::new(FrameWindow::at_buffer_corner(400.0, 300.0), 0.1)
}

fn shifts((x, y): (f64, f64)) -> ProbeShifts {
    ProbeShifts::of(&TargetToReference::translation(x, y), &layout())
}

/// Пара с чистыми переносами: гироскоп — сдвиг `gyro`, правда (картинка «с нуля») — `image`, путь продукта
/// совпадает с правдой, разброс плиток `scatter`.
fn pair(gyro: (f64, f64), image: (f64, f64), scatter: f64) -> PairRecord {
    pair_with_product_path(gyro, image, image, scatter)
}

/// То же, но путь продукта (совмещение от подсказки) отдельно: `product_path`.
fn pair_with_product_path(gyro: (f64, f64), image: (f64, f64), product_path: (f64, f64), scatter: f64) -> PairRecord {
    PairRecord {
        reference_frame: 0,
        target_frame: 1,
        adjacency: PairAdjacency::Adjacent,
        image: ImageSide::Measured(ImageMeasure {
            shifts: shifts(image),
            total_tiles: 24,
            usable_tiles: 24,
            inlier_tiles: 24,
            outlier_tiles: 0,
            residual_rms_px: 0.1,
            product_path: ProductPathImage::Measured {
                shifts: shifts(product_path),
            },
        }),
        gyro: GyroSide::Measured(GyroMeasure {
            one_band: shifts(gyro),
            banded: shifts(gyro),
            rotation_device_rad: [0.0; 3],
        }),
        product: ProductSide::NotApplicable,
        moving: None,
        tile_samples: Vec::new(),
        tile_scatter_px: Some(scatter),
    }
}

/// Пара, где «с нуля» не сошлось, а путь продукта сошёлся сдвигом `product_path`.
fn pair_without_truth(gyro: (f64, f64), product_path: (f64, f64)) -> PairRecord {
    let mut record = pair(gyro, product_path, 1.0);
    record.image = ImageSide::NoTruth {
        reason: "TooFewInliers".to_owned(),
        product_path: ProductPathImage::Measured {
            shifts: shifts(product_path),
        },
    };
    record
}

#[test]
fn axis_gains_are_measured_separately_and_a_silent_axis_gets_none() {
    // По x картинка = 0,9 гироскопа, по y = 1,2; ось x движется заметно, y тоже.
    let pairs: Vec<PairRecord> = (1..=8)
        .map(|step| {
            let gyro = f64::from(step);
            pair((gyro, gyro), (0.9 * gyro, 1.2 * gyro), 1.0)
        })
        .collect();
    let refs: Vec<&PairRecord> = pairs.iter().collect();
    let gains = axis_gains(&refs, &MeasureSettings::default());
    assert!(
        (gains.x.unwrap() - 0.9).abs() < 1e-9 && (gains.y.unwrap() - 1.2).abs() < 1e-9,
        "{gains:?}"
    );

    let only_y: Vec<PairRecord> = (1..=8)
        .map(|step| pair((0.0, f64::from(step)), (0.0, f64::from(step)), 1.0))
        .collect();
    let refs: Vec<&PairRecord> = only_y.iter().collect();
    let gains = axis_gains(&refs, &MeasureSettings::default());
    assert_eq!(gains.x, None, "по неподвижной оси отношения нет");
    assert!((gains.y.unwrap() - 1.0).abs() < 1e-9);
}

#[test]
fn scatter_that_grows_with_motion_has_a_positive_slope_and_a_flat_one_has_none() {
    // Разброс = 0,5 · сдвиг + 1: параллакс. Сдвиги 1…9.
    let growing: Vec<PairRecord> = (1..=9)
        .map(|step| {
            let motion = f64::from(step);
            pair((motion, 0.0), (motion, 0.0), 0.5 * motion + 1.0)
        })
        .collect();
    let refs: Vec<&PairRecord> = growing.iter().collect();
    let scatter = scatter_vs_motion(&refs, &MeasureSettings::default());
    assert!((scatter.slope.unwrap() - 0.5).abs() < 1e-9, "{scatter:?}");
    assert!(
        scatter.high_motion_p50.unwrap() > scatter.low_motion_p50.unwrap() + 2.5,
        "{scatter:?}"
    );

    let flat: Vec<PairRecord> = (1..=9)
        .map(|step| pair((f64::from(step), 0.0), (f64::from(step), 0.0), 2.0))
        .collect();
    let refs: Vec<&PairRecord> = flat.iter().collect();
    let scatter = scatter_vs_motion(&refs, &MeasureSettings::default());
    assert!(scatter.slope.unwrap().abs() < 1e-9);
    assert_eq!(scatter.low_motion_p50, scatter.high_motion_p50);
}

#[test]
fn too_few_pairs_give_no_scatter_verdict() {
    let few: Vec<PairRecord> = (1..=3)
        .map(|step| pair((f64::from(step), 0.0), (f64::from(step), 0.0), 1.0))
        .collect();
    let refs: Vec<&PairRecord> = few.iter().collect();
    assert_eq!(scatter_vs_motion(&refs, &MeasureSettings::default()).slope, None);
}

#[test]
fn the_stabilization_fraction_comes_from_the_truth_and_the_product_path_is_reported_apart() {
    // Путь продукта повторяет гироскоп (1,0), правда «с нуля» — только 0,2 гироскопа: погашено 80 %.
    let pairs: Vec<PairRecord> = (2..=9)
        .map(|step| {
            let gyro = f64::from(step);
            pair_with_product_path((gyro, 0.0), (0.2 * gyro, 0.0), (gyro, 0.0), 1.0)
        })
        .collect();
    let refs: Vec<&PairRecord> = pairs.iter().collect();
    let settings = MeasureSettings::default();
    let StabilizationAbsorbed::Measured { fraction: truth, .. } =
        stabilization_absorbed(&refs, &settings, ImageAnswer::Truth)
    else {
        panic!("по правде")
    };
    let StabilizationAbsorbed::Measured {
        fraction: product_path, ..
    } = stabilization_absorbed(&refs, &settings, ImageAnswer::ProductPath)
    else {
        panic!("по пути продукта")
    };
    assert!(
        (truth - 0.8).abs() < 1e-9 && product_path.abs() < 1e-9,
        "{truth} / {product_path}"
    );
    // Остаток центра — против правды (|гироскоп − 0,2·гироскоп|), путь продукта — отдельный столбец (≈ 0).
    let residual = residual_stats(&refs);
    assert!((residual.center.max.unwrap() - 0.8 * 9.0).abs() < 1e-9, "{residual:?}");
    assert!(residual.center_vs_product_path.max.unwrap() < 1e-9, "{residual:?}");
}

#[test]
fn a_pair_without_truth_is_counted_and_never_replaced_by_the_product_path() {
    // Две пары с правдой (картинка = гироскоп) и одна без неё, где путь продукта ушёл на 5 px от гироскопа.
    let pairs = [
        pair((3.0, 0.0), (3.0, 0.0), 1.0),
        pair((4.0, 0.0), (4.0, 0.0), 1.0),
        pair_without_truth((6.0, 0.0), (1.0, 0.0)),
    ];
    let refs: Vec<&PairRecord> = pairs.iter().collect();
    let counts = count_pairs(&pairs, &refs, 0);
    assert_eq!((counts.adjacent, counts.usable, counts.no_truth), (3, 2, 1));
    let residual = residual_stats(&refs);
    assert_eq!(residual.center.count, 2, "пара без правды в остатки не идёт");
    assert!(residual.center.max.unwrap() < 1e-9, "{residual:?}");
    let StabilizationAbsorbed::Measured { pairs_used, fraction } =
        stabilization_absorbed(&refs, &MeasureSettings::default(), ImageAnswer::Truth)
    else {
        panic!("по правде")
    };
    assert_eq!(pairs_used, 2);
    assert!(
        fraction.abs() < 1e-9,
        "путь продукта пары без правды не подменил её: {fraction}"
    );
}
