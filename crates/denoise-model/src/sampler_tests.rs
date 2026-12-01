use camera_contract::geometry::PixelSize;
use camera_motion::TargetToReference;

use super::*;
use crate::clip::SensorSaturation;
use crate::memory::SaturationMap;
use crate::plane::{BayerLayout, CountPlane, MosaicColour, MosaicPlane, PlaneGeometry, PlaneOrigin};

const LAYOUTS: [BayerLayout; 4] = [
    BayerLayout::Rggb,
    BayerLayout::Grbg,
    BayerLayout::Gbrg,
    BayerLayout::Bggr,
];
const SAMPLERS: [HistorySampler; 3] = [
    HistorySampler::Nearest,
    HistorySampler::Bilinear,
    HistorySampler::CatmullRom,
];

fn geometry(width: u32, height: u32, origin: PlaneOrigin, layout: BayerLayout) -> PlaneGeometry {
    PlaneGeometry::new(PixelSize::new(width, height), origin, layout).unwrap()
}

fn plane_from(geometry: PlaneGeometry, value_at: impl Fn(u32, u32) -> f32) -> MosaicPlane {
    let mut values = Vec::with_capacity(geometry.sample_count());
    for y in 0..geometry.height() {
        for x in 0..geometry.width() {
            values.push(value_at(x, y));
        }
    }
    MosaicPlane::new(geometry, values).unwrap()
}

fn counts_from(geometry: PlaneGeometry, count_at: impl Fn(u32, u32) -> f32) -> CountPlane {
    let mut counts = Vec::with_capacity(geometry.sample_count());
    for y in 0..geometry.height() {
        for x in 0..geometry.width() {
            counts.push(count_at(x, y));
        }
    }
    CountPlane::new(geometry, counts).unwrap()
}

/// Память без насыщенных отсчётов из значений и карты накопления.
fn with_counts(values: &MosaicPlane, counts: &CountPlane) -> TemporalMemory {
    TemporalMemory::new(
        values.clone(),
        counts.clone(),
        SaturationMap::unsaturated(*values.geometry()),
    )
    .unwrap()
}

fn shift(dx: f64, dy: f64, origin: PlaneOrigin) -> HistoryWarp {
    HistoryWarp::Transform(PlaneTransform::from_buffer(
        &TargetToReference::translation(dx, dy),
        origin,
    ))
}

/// Своя постоянная у каждого цвета; два зелёных различаются.
fn colour_constant(colour: MosaicColour) -> f32 {
    match colour {
        MosaicColour::Red => 0.125,
        MosaicColour::GreenOnRedRow => 0.5,
        MosaicColour::GreenOnBlueRow => 0.75,
        MosaicColour::Blue => -0.0625,
    }
}

#[test]
fn colours_never_mix_on_all_layouts_and_fractional_moves() {
    let warps = [
        TargetToReference::translation(0.3, 0.7),
        TargetToReference::translation(1.0, 0.0),
        TargetToReference::translation(-2.5, 1.25),
        TargetToReference {
            // Малый поворот с масштабом: у каждой точки свой дробный перенос.
            matrix: [[1.01, -0.02, 0.4], [0.02, 0.99, -0.3], [0.0, 0.0, 1.0]],
        },
    ];
    for layout in LAYOUTS {
        for origin in [PlaneOrigin { left: 0, top: 0 }, PlaneOrigin { left: 3, top: 1 }] {
            let plane_geometry = geometry(14, 12, origin, layout);
            let memory = plane_from(plane_geometry, |x, y| colour_constant(plane_geometry.colour_at(x, y)));
            let counts = CountPlane::single_frame(plane_geometry);
            for warp in warps {
                let warp = HistoryWarp::Transform(PlaneTransform::from_buffer(&warp, origin));
                for sampler in SAMPLERS {
                    let mut sampled = 0;
                    for y in 0..12 {
                        for x in 0..14 {
                            if let Some(history) = sample_history(&with_counts(&memory, &counts), warp, sampler, x, y) {
                                let expected = colour_constant(plane_geometry.colour_at(x, y));
                                assert_eq!(history.value, expected, "{layout:?} {sampler:?} ({x}, {y})");
                                sampled += 1;
                            }
                        }
                    }
                    assert!(sampled > 60, "{layout:?} {sampler:?}: прочитано {sampled}");
                }
            }
        }
    }
}

#[test]
fn identity_reads_memory_bit_exactly() {
    let plane_geometry = geometry(8, 6, PlaneOrigin { left: 1, top: 0 }, BayerLayout::Grbg);
    let memory = plane_from(plane_geometry, |x, y| match (x + y) % 3 {
        0 => -0.0,
        1 => -0.003 * x as f32,
        _ => 0.1 + 0.37 * y as f32,
    });
    let counts = counts_from(plane_geometry, |x, _| 1.0 + x as f32);
    let identity = HistoryWarp::Transform(PlaneTransform::from_buffer(
        &TargetToReference::IDENTITY,
        plane_geometry.origin(),
    ));
    for warp in [HistoryWarp::Identity, identity] {
        for sampler in SAMPLERS {
            for y in 0..6 {
                for x in 0..8 {
                    let history = sample_history(&with_counts(&memory, &counts), warp, sampler, x, y).unwrap();
                    assert_eq!(history.value.to_bits(), memory.value(x, y).to_bits());
                    assert_eq!(history.count, counts.count(x, y));
                }
            }
        }
    }
}

#[test]
fn whole_subgrid_shift_reads_the_shifted_sample_exactly() {
    let origin = PlaneOrigin { left: 0, top: 1 };
    let plane_geometry = geometry(10, 8, origin, BayerLayout::Bggr);
    let memory = plane_from(plane_geometry, |x, y| (x as f32 * 0.731).sin() - y as f32 * 0.017);
    let counts = CountPlane::single_frame(plane_geometry);
    // +2 по x, −2 по y: ровно один узел подсетки цвета.
    let warp = shift(2.0, -2.0, origin);
    for sampler in SAMPLERS {
        for y in 2..8 {
            for x in 0..8 {
                let history = sample_history(&with_counts(&memory, &counts), warp, sampler, x, y).unwrap();
                assert_eq!(
                    history.value.to_bits(),
                    memory.value(x + 2, y - 2).to_bits(),
                    "{sampler:?}"
                );
            }
        }
        assert_eq!(
            sample_history(&with_counts(&memory, &counts), warp, sampler, 8, 4),
            None
        );
    }
}

#[test]
fn bilinear_and_catmull_rom_reproduce_a_linear_ramp() {
    let origin = PlaneOrigin { left: 1, top: 1 };
    let plane_geometry = geometry(16, 12, origin, BayerLayout::Rggb);
    let ramp = |x: f64, y: f64| 0.01 * x - 0.02 * y + 0.05;
    let memory = plane_from(plane_geometry, |x, y| ramp(f64::from(x), f64::from(y)) as f32);
    let counts = CountPlane::single_frame(plane_geometry);
    let (dx, dy) = (0.5, 1.25);
    for sampler in [HistorySampler::Bilinear, HistorySampler::CatmullRom] {
        let mut sampled = 0;
        for y in 0..12 {
            for x in 0..16 {
                // Catmull–Rom у края повторяет крайний узел и линейность там не обязан держать:
                // проверяем его там, где все четыре узла каждой оси внутри плоскости.
                let interior = (3..=11).contains(&x) && (3..=6).contains(&y);
                if sampler == HistorySampler::CatmullRom && !interior {
                    continue;
                }
                let Some(history) =
                    sample_history(&with_counts(&memory, &counts), shift(dx, dy, origin), sampler, x, y)
                else {
                    continue;
                };
                let expected = ramp(f64::from(x) + dx, f64::from(y) + dy);
                assert!(
                    (f64::from(history.value) - expected).abs() < 1e-6,
                    "{sampler:?} ({x}, {y})"
                );
                sampled += 1;
            }
        }
        assert!(sampled >= 36, "{sampler:?}: {sampled}");
    }
}

#[test]
fn nearest_picks_the_closest_same_colour_node() {
    let origin = PlaneOrigin { left: 0, top: 0 };
    let plane_geometry = geometry(8, 4, origin, BayerLayout::Rggb);
    let memory = plane_from(plane_geometry, |x, _| x as f32);
    let counts = CountPlane::single_frame(plane_geometry);
    // Отсчёт 2 со сдвигом +0,9: точка 2,9 → ближайший узел своего цвета 2 (а не 3 другого цвета).
    let near = sample_history(
        &with_counts(&memory, &counts),
        shift(0.9, 0.0, origin),
        HistorySampler::Nearest,
        2,
        0,
    );
    assert_eq!(near.map(|history| history.value), Some(2.0));
    // Сдвиг +1,1: точка 3,1 → узел 4.
    let far = sample_history(
        &with_counts(&memory, &counts),
        shift(1.1, 0.0, origin),
        HistorySampler::Nearest,
        2,
        0,
    );
    assert_eq!(far.map(|history| history.value), Some(4.0));
}

#[test]
fn outside_the_subgrid_span_there_is_no_memory() {
    let origin = PlaneOrigin { left: 0, top: 0 };
    let plane_geometry = geometry(8, 8, origin, BayerLayout::Rggb);
    let memory = plane_from(plane_geometry, |_, _| 0.3);
    let counts = CountPlane::single_frame(plane_geometry);
    for sampler in SAMPLERS {
        // Последний узел цвета (6, 6) — внутри; на волосок дальше по подсетке — снаружи.
        assert!(sample_history(&with_counts(&memory, &counts), shift(6.0, 6.0, origin), sampler, 0, 0).is_some());
        assert_eq!(
            sample_history(&with_counts(&memory, &counts), shift(6.01, 0.0, origin), sampler, 0, 0),
            None
        );
        assert_eq!(
            sample_history(&with_counts(&memory, &counts), shift(-0.01, 0.0, origin), sampler, 0, 0),
            None
        );
        assert_eq!(
            sample_history(
                &with_counts(&memory, &counts),
                shift(-1000.0, 0.0, origin),
                sampler,
                3,
                3
            ),
            None
        );
    }
}

#[test]
fn a_contributing_node_without_memory_voids_the_sample_and_count_is_the_nearest_nodes() {
    let origin = PlaneOrigin { left: 0, top: 0 };
    let plane_geometry = geometry(12, 4, origin, BayerLayout::Rggb);
    let memory = plane_from(plane_geometry, |_, _| 0.2);
    // Узел x = 6 своей подсетки без памяти, остальные — с разным числом кадров.
    let counts = counts_from(plane_geometry, |x, _| match x {
        6 => 0.0,
        4 => 3.0,
        _ => 5.0,
    });
    let between_4_and_6 = shift(1.0, 0.0, origin);
    assert_eq!(
        sample_history(
            &with_counts(&memory, &counts),
            between_4_and_6,
            HistorySampler::Bilinear,
            4,
            0
        ),
        None
    );
    // Между 2 и 4 ровно посередине: ближайший — следующий узел (x = 4, 3 кадра).
    let between_2_and_4 = sample_history(
        &with_counts(&memory, &counts),
        between_4_and_6,
        HistorySampler::Bilinear,
        2,
        0,
    )
    .unwrap();
    assert_eq!(between_2_and_4.count, 3.0);
    // Ближе к узлу x = 2 (5 кадров): счёт — его, хотя узел x = 4 с 3 кадрами тоже с весом (пакет I: наименьший счёт
    // раздувал сброшенную память на след выборки). Значение при этом интерполируется обоими узлами. (Catmull–Rom здесь
    // задел бы узел x = 6 без памяти — его правило счёта проверяет тест «сброшенный остаётся одним».)
    let near_2 = sample_history(
        &with_counts(&memory, &counts),
        shift(0.5, 0.0, origin),
        HistorySampler::Bilinear,
        2,
        0,
    )
    .unwrap();
    assert_eq!(near_2.count, 5.0);
    assert!((near_2.value - 0.2).abs() < 1e-6, "{}", near_2.value);
    // Ближайший не трогает узел 6, если ближе узел 4.
    let nearest = sample_history(
        &with_counts(&memory, &counts),
        shift(0.8, 0.0, origin),
        HistorySampler::Nearest,
        4,
        0,
    );
    assert_eq!(nearest.map(|history| history.count), Some(3.0));
}

#[test]
fn catmull_rom_uses_four_nodes_and_repeats_the_edge_node() {
    let origin = PlaneOrigin { left: 0, top: 0 };
    let plane_geometry = geometry(12, 4, origin, BayerLayout::Rggb);
    let counts = CountPlane::single_frame(plane_geometry);
    // Узлы своего цвета по строке: [0, 0, 1, 0, 0, 0] (единица в отсчёте x = 4, узел 2).
    let pulse = plane_from(plane_geometry, |x, _| if x == 4 { 1.0 } else { 0.0 });
    // Отсчёт x = 2 (узел 1) со сдвигом +1: середина между узлами 1 и 2, t = 0,5.
    let midway = shift(1.0, 0.0, origin);
    let cubic = sample_history(&with_counts(&pulse, &counts), midway, HistorySampler::CatmullRom, 2, 0).unwrap();
    // Веса при t = 0,5: (−1/16, 9/16, 9/16, −1/16) → 9/16; билинейная дала бы 1/2.
    assert_eq!(cubic.value, 0.5625);
    let linear = sample_history(&with_counts(&pulse, &counts), midway, HistorySampler::Bilinear, 2, 0).unwrap();
    assert_eq!(linear.value, 0.5);
    // У края: узел «−1» — повтор узла 0. Единица в узле 0 даёт −1/16 + 9/16 = 1/2
    // (с нулём за краем было бы 9/16).
    let edge = plane_from(plane_geometry, |x, _| if x == 0 { 1.0 } else { 0.0 });
    let at_edge = sample_history(&with_counts(&edge, &counts), midway, HistorySampler::CatmullRom, 0, 0).unwrap();
    assert_eq!(at_edge.value, 0.5);
}

#[test]
fn a_saturated_contributing_node_marks_the_history_saturated() {
    let origin = PlaneOrigin { left: 0, top: 0 };
    let plane_geometry = geometry(12, 4, origin, BayerLayout::Rggb);
    let values = plane_from(plane_geometry, |_, _| 0.4);
    // Насыщен только отсчёт x = 6, y = 0.
    let marks = (0..4)
        .flat_map(|y| {
            (0..12).map(move |x| {
                if (x, y) == (6, 0) {
                    SensorSaturation::Saturated
                } else {
                    SensorSaturation::Unsaturated
                }
            })
        })
        .collect();
    let memory = TemporalMemory::new(
        values,
        CountPlane::single_frame(plane_geometry),
        SaturationMap::new(plane_geometry, marks).unwrap(),
    )
    .unwrap();
    let saturation_at = |x, dx| {
        sample_history(&memory, shift(dx, 0.0, origin), HistorySampler::Bilinear, x, 0)
            .map(|history| history.saturation)
    };
    // Между узлами 4 и 6 — насыщенный узел с весом; между 2 и 4 — нет.
    assert_eq!(saturation_at(4, 1.0), Some(SensorSaturation::Saturated));
    assert_eq!(saturation_at(2, 1.0), Some(SensorSaturation::Unsaturated));
    // Точное попадание читает метку как есть.
    assert_eq!(saturation_at(6, 0.0), Some(SensorSaturation::Saturated));
}

/// Сессия 05, пакет I (дефект «квадратов» карты накопления, серия владельца `20261130-071016_cam2`): в накопленном
/// неподвижном поле один отсчёт, чья память сброшена (выброс шума, счёт 1), ОБЯЗАН остаться одним отсчётом с малым
/// счётом, сколько бы кадров с дробным дрожанием ни прошло, — при любом способе выборки. Старое правило «счёт —
/// наименьший среди узлов с весом» каждым кадром раздувало его на один след выборки (2×2 узла у билинейной, 4×4 — у
/// Catmull–Rom), а восстанавливалось поле лишь на +1 за кадр: росли квадраты.
///
/// Модель кадра здесь — только карта накопления: каждый отсчёт цели складывает память (`счёт истории + 1`, не выше
/// предела), значения поля постоянные. Так проверяется ровно правило выборки счёта.
#[test]
fn a_single_dropped_sample_stays_single_after_frames_of_sub_pixel_jitter_for_every_sampler() {
    const SIDE: u32 = 32;
    const CAP: f32 = 16.0;
    const FRAMES: usize = 8;
    let dropped = (16_u32, 16_u32);
    let origin = PlaneOrigin { left: 0, top: 0 };
    let plane_geometry = geometry(SIDE, SIDE, origin, BayerLayout::Rggb);
    let values = plane_from(plane_geometry, |_, _| 0.3);
    // Дрожание руки: дробные сдвиги туда-обратно (поле в среднем стоит на месте).
    let jitter = [(0.3, 0.2), (-0.3, -0.2), (0.45, -0.35), (-0.45, 0.35)];
    for sampler in SAMPLERS {
        let mut counts = counts_from(plane_geometry, |x, y| if (x, y) == dropped { 1.0 } else { CAP });
        for frame in 0..FRAMES {
            let (dx, dy) = jitter[frame % jitter.len()];
            let memory = with_counts(&values, &counts);
            let warp = shift(dx, dy, origin);
            counts = counts_from(plane_geometry, |x, y| {
                // Край, где выборка выходит за подсетку, начинает память заново (как в рамке).
                sample_history(&memory, warp, sampler, x, y).map_or(1.0, |history| (history.count + 1.0).min(CAP))
            });
        }
        // Внутри кадра (без полосы края, где выборка законно начинает заново) ниже предела — только сброшенный.
        let margin = 4;
        let low: Vec<(u32, u32)> = (margin..SIDE - margin)
            .flat_map(|y| (margin..SIDE - margin).map(move |x| (x, y)))
            .filter(|&(x, y)| counts.count(x, y) < CAP)
            .collect();
        assert_eq!(low, vec![dropped], "{sampler:?}: сброшенный отсчёт расползся");
        assert_eq!(
            counts.count(dropped.0, dropped.1),
            1.0 + FRAMES as f32,
            "{sampler:?}: сброшенный копит по кадру"
        );
    }
}
