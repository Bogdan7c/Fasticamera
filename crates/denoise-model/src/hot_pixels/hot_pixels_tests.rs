//! Тесты коррекции горячих, холодных и статически дефектных пикселей (результат, а не вызов).

use camera_contract::geometry::PixelSize;
use noise_model::{ChannelNoise, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::clip::ClipLevel;
use crate::driver::FrameInput;
use crate::noise_thresholds::NoiseThresholds;
use crate::plane::{BayerLayout, ClipPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};

fn test_noise() -> NoiseModel {
    NoiseModel::from_channels([
        ChannelNoise { shot: 1e-3, read: 4e-5 },
        ChannelNoise {
            shot: 1.1e-3,
            read: 4.5e-5,
        },
        ChannelNoise {
            shot: 0.9e-3,
            read: 3.5e-5,
        },
        ChannelNoise {
            shot: 1.2e-3,
            read: 5e-5,
        },
    ])
    .unwrap()
}

fn ready_noise() -> NoiseThresholds {
    NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model: test_noise(),
        provenance: NoiseModelProvenance::PhoneProfile,
    })
}

fn unity_clip() -> ClipLevel {
    ClipLevel::new(1.0).unwrap()
}

fn flat_frame(width: u32, height: u32, layout: BayerLayout, values: Vec<f32>) -> (PlaneGeometry, MosaicPlane) {
    let geometry = PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
    let mosaic = MosaicPlane::new(geometry, values).unwrap();
    (geometry, mosaic)
}

#[test]
fn isolated_hot_and_cold_pixels_are_removed_across_all_layouts_and_borders() {
    for layout in [
        BayerLayout::Rggb,
        BayerLayout::Grbg,
        BayerLayout::Gbrg,
        BayerLayout::Bggr,
    ] {
        let (w, h) = (16, 16);
        let mut vals = vec![0.10_f32; (w * h) as usize];
        // Внутренний горячий, угловой горячий и внутренний холодный пиксели.
        vals[7 * w as usize + 7] = 0.45;
        vals[0] = 0.50;
        vals[10 * w as usize + 10] = -0.15;

        let (geometry, mosaic) = flat_frame(w, h, layout, vals);
        let gains = GainPlane::unity(geometry);
        let clip = ClipPlane::uniform(geometry, unity_clip());
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };

        let (out, outcome) =
            run_hot_pixel_correction(&input, &ready_noise(), None, &HotPixelParams::default()).unwrap();
        assert_eq!(
            outcome,
            HotPixelOutcome::Applied {
                replaced_pixels: 3,
                static_map_used: false
            }
        );
        assert!((out.value(7, 7) - 0.10).abs() < 1e-6);
        assert!((out.value(0, 0) - 0.10).abs() < 1e-6);
        assert!((out.value(10, 10) - 0.10).abs() < 1e-6);
    }
}

#[test]
fn three_pixel_bright_points_are_preserved_in_all_geometries() {
    let (w, h) = (16, 16);
    let geometries: [Vec<(u32, u32)>; 4] = [
        vec![(7, 8), (8, 8), (9, 8)], // горизонтальная тройка
        vec![(8, 7), (8, 8), (8, 9)], // вертикальная тройка
        vec![(8, 8), (9, 8), (8, 9)], // Г-образная тройка
        vec![(7, 7), (8, 8), (9, 9)], // диагональная тройка
    ];

    for pts in geometries {
        let mut vals = vec![0.05_f32; (w * h) as usize];
        for &(x, y) in &pts {
            vals[(y * w + x) as usize] = 0.35;
        }
        let (geometry, mosaic) = flat_frame(w, h, BayerLayout::Bggr, vals);
        let gains = GainPlane::unity(geometry);
        let clip = ClipPlane::uniform(geometry, unity_clip());
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };

        let (out, outcome) =
            run_hot_pixel_correction(&input, &ready_noise(), None, &HotPixelParams::default()).unwrap();
        assert_eq!(
            outcome,
            HotPixelOutcome::Applied {
                replaced_pixels: 0,
                static_map_used: false
            },
            "тройка {pts:?} должна остаться нетронутой"
        );
        for &(x, y) in &pts {
            assert!((out.value(x, y) - 0.35).abs() < 1e-6, "пиксель ({x},{y}) съеден");
        }
    }
}

#[test]
fn saturated_coloured_wall_and_wide_unequal_greens_do_not_trigger_false_correction() {
    let (w, h) = (16, 16);
    let geometry =
        PlaneGeometry::new(PixelSize::new(w, h), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Bggr).unwrap();
    // Однородная красная стенка с неравными зелёными (как у ширика +15 %).
    let mut vals = vec![0.0_f32; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            vals[geometry.index(x, y)] = match (x & 1, y & 1) {
                (0, 0) => 0.02, // B
                (1, 0) => 0.12, // G_b
                (0, 1) => 0.10, // G_r (-17%)
                (1, 1) => 0.85, // R
                _ => unreachable!(),
            };
        }
    }
    let mosaic = MosaicPlane::new(geometry, vals).unwrap();
    let gains = GainPlane::unity(geometry);
    let clip = ClipPlane::uniform(geometry, unity_clip());
    let input = FrameInput {
        mosaic: &mosaic,
        gains: &gains,
        clip: &clip,
    };

    let (out, outcome) = run_hot_pixel_correction(&input, &ready_noise(), None, &HotPixelParams::default()).unwrap();
    assert_eq!(
        outcome,
        HotPixelOutcome::Applied {
            replaced_pixels: 0,
            static_map_used: false
        }
    );
    assert_eq!(out.values(), mosaic.values());
}

#[test]
fn static_defect_map_replaces_marked_pixels_and_roundtrips_json() {
    let (w, h) = (16, 16);
    let map = StaticDefectMap::new("1", PixelSize::new(w, h), [(5, 4), (12, 11), (5, 4)]).unwrap();
    let parsed = StaticDefectMap::parse(&map.to_json().unwrap()).unwrap();
    assert_eq!(parsed, map);
    let bitmask = parsed.pack_bitmask(PixelSize::new(w, h)).unwrap();
    assert!(!bitmask.is_empty());

    let mut vals = vec![0.20_f32; (w * h) as usize];
    // Даже небольшое отклонение +0.04 (ниже динамического 6σ), но помечено статической картой:
    vals[4 * w as usize + 5] = 0.24;
    vals[11 * w as usize + 12] = 0.16;

    let (geometry, mosaic) = flat_frame(w, h, BayerLayout::Bggr, vals);
    let gains = GainPlane::unity(geometry);
    let clip = ClipPlane::uniform(geometry, unity_clip());
    let input = FrameInput {
        mosaic: &mosaic,
        gains: &gains,
        clip: &clip,
    };

    let (out, outcome) =
        run_hot_pixel_correction(&input, &ready_noise(), Some(&parsed), &HotPixelParams::default()).unwrap();
    assert_eq!(
        outcome,
        HotPixelOutcome::Applied {
            replaced_pixels: 2,
            static_map_used: true
        }
    );
    assert!((out.value(5, 4) - 0.20).abs() < 1e-6);
    assert!((out.value(12, 11) - 0.20).abs() < 1e-6);
}

#[test]
fn missing_noise_model_bypasses_bit_exact_with_named_reason() {
    let (w, h) = (16, 16);
    let mut vals = vec![0.10_f32; (w * h) as usize];
    vals[7 * w as usize + 7] = 0.90;
    let (geometry, mosaic) = flat_frame(w, h, BayerLayout::Bggr, vals);
    let gains = GainPlane::unity(geometry);
    let clip = ClipPlane::uniform(geometry, unity_clip());
    let input = FrameInput {
        mosaic: &mosaic,
        gains: &gains,
        clip: &clip,
    };
    let missing = NoiseThresholds::Unavailable(NoModelReason::IsoOutsideTable { min: 100, max: 6400 });
    let (out, outcome) = run_hot_pixel_correction(&input, &missing, None, &HotPixelParams::default()).unwrap();
    assert_eq!(
        outcome,
        HotPixelOutcome::Bypassed(NoModelReason::IsoOutsideTable { min: 100, max: 6400 })
    );
    assert_eq!(out.values(), mosaic.values());
}
