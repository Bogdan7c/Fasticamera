use camera_contract::geometry::PixelSize;

use super::{DemosaicCandidate, demosaic_candidate};
use crate::cfa::BayerPattern;
use crate::demosaic::demosaic_quality;
use crate::metrics::{Psnr, psnr};
use crate::test_patterns::{color_bars, flat_color, mosaic_from_rgb, slanted_edge, zone_plate};

const ALL_PATTERNS: [BayerPattern; 4] = [
    BayerPattern::RGGB,
    BayerPattern::BGGR,
    BayerPattern::GRBG,
    BayerPattern::GBRG,
];

fn max_channel_diff(a: &crate::image::LinearCameraRgb, b: &crate::image::LinearCameraRgb) -> f32 {
    a.pixels()
        .iter()
        .zip(b.pixels())
        .flat_map(|(pa, pb)| (0..3).map(move |c| (pa[c] - pb[c]).abs()))
        .fold(0.0_f32, f32::max)
}

fn channel_psnr(reference: &crate::image::LinearCameraRgb, sample: &crate::image::LinearCameraRgb) -> f64 {
    let ref_flat: Vec<f32> = reference.pixels().iter().flat_map(|p| *p).collect();
    let smp_flat: Vec<f32> = sample.pixels().iter().flat_map(|p| *p).collect();
    match psnr(&ref_flat, &smp_flat, 1.0).unwrap() {
        Psnr::Finite(db) => db,
        Psnr::Identical => f64::INFINITY,
    }
}

fn false_color_chroma_on_gray(image: &crate::image::LinearCameraRgb) -> f64 {
    let sum: f64 = image
        .pixels()
        .iter()
        .map(|p| {
            let rg = f64::from(p[0] - p[1]).abs();
            let gb = f64::from(p[1] - p[2]).abs();
            let rb = f64::from(p[0] - p[2]).abs();
            rg.max(gb).max(rb)
        })
        .sum();
    sum / image.pixels().len() as f64
}

#[test]
fn flat_color_recovers_exact_rgb_across_all_cfa_and_small_sizes() {
    let color = [0.73_f32, 0.41_f32, 0.29_f32];
    for size in [PixelSize::new(4, 4), PixelSize::new(6, 6), PixelSize::new(8, 8)] {
        let truth = flat_color(size, color).unwrap();
        for pattern in ALL_PATTERNS {
            let mosaic = mosaic_from_rgb(&truth, pattern).unwrap();
            for candidate in DemosaicCandidate::ALL {
                let actual = demosaic_candidate(&mosaic, candidate);
                let err = max_channel_diff(&truth, &actual);
                assert!(err < 1e-6, "{candidate:?} {pattern:?} {size:?}: max err {err} >= 1e-6");
            }
        }
    }
}

#[test]
fn menon_candidate_matches_demosaic_quality_bit_for_bit() {
    let size = PixelSize::new(32, 32);
    let truth = zone_plate(size, 0.4).unwrap();
    let mosaic = mosaic_from_rgb(&truth, BayerPattern::BGGR).unwrap();
    let candidate_out = demosaic_candidate(&mosaic, DemosaicCandidate::Menon);
    let direct_out = demosaic_quality(&mosaic);
    assert_eq!(candidate_out.pixels(), direct_out.pixels());
}

#[test]
fn hamilton_adams_and_half_res_guided_outperform_bilinear_on_edges_and_zone_plate() {
    let size = PixelSize::new(64, 64);
    let edge = slanted_edge(size, 18.0, 0.1, 0.9).unwrap();
    let plate = zone_plate(size, 0.42).unwrap();
    let bars = color_bars(size, 0.8).unwrap();

    for pattern in ALL_PATTERNS {
        let edge_mosaic = mosaic_from_rgb(&edge, pattern).unwrap();
        let plate_mosaic = mosaic_from_rgb(&plate, pattern).unwrap();
        let bars_mosaic = mosaic_from_rgb(&bars, pattern).unwrap();

        let edge_bil = demosaic_candidate(&edge_mosaic, DemosaicCandidate::Bilinear);
        let edge_ha = demosaic_candidate(&edge_mosaic, DemosaicCandidate::HamiltonAdams);
        let edge_hrc = demosaic_candidate(&edge_mosaic, DemosaicCandidate::HalfResGuided);

        assert!(
            channel_psnr(&edge, &edge_ha) > channel_psnr(&edge, &edge_bil),
            "{pattern:?}: HA edge PSNR should beat Bilinear"
        );
        assert!(
            channel_psnr(&edge, &edge_hrc) > channel_psnr(&edge, &edge_bil),
            "{pattern:?}: HalfResGuided edge PSNR should beat Bilinear"
        );
        assert!(
            false_color_chroma_on_gray(&edge_ha) < false_color_chroma_on_gray(&edge_bil),
            "{pattern:?}: HA should have less false color on slanted edge than Bilinear"
        );
        assert!(
            false_color_chroma_on_gray(&edge_hrc) < false_color_chroma_on_gray(&edge_bil),
            "{pattern:?}: HalfResGuided should have less false color on slanted edge than Bilinear"
        );

        let plate_bil = demosaic_candidate(&plate_mosaic, DemosaicCandidate::Bilinear);
        let plate_ha = demosaic_candidate(&plate_mosaic, DemosaicCandidate::HamiltonAdams);
        let plate_hrc = demosaic_candidate(&plate_mosaic, DemosaicCandidate::HalfResGuided);
        let plate_menon = demosaic_candidate(&plate_mosaic, DemosaicCandidate::Menon);
        assert!(
            channel_psnr(&plate, &plate_ha) > channel_psnr(&plate, &plate_bil),
            "{pattern:?}: HA zone plate PSNR should beat Bilinear"
        );
        assert!(
            channel_psnr(&plate, &plate_hrc) > channel_psnr(&plate, &plate_bil),
            "{pattern:?}: HalfResGuided zone plate PSNR should beat Bilinear"
        );

        let bars_bil = demosaic_candidate(&bars_mosaic, DemosaicCandidate::Bilinear);
        let bars_ha = demosaic_candidate(&bars_mosaic, DemosaicCandidate::HamiltonAdams);
        let bars_hrc = demosaic_candidate(&bars_mosaic, DemosaicCandidate::HalfResGuided);
        let bars_menon = demosaic_candidate(&bars_mosaic, DemosaicCandidate::Menon);
        for (name, img) in [
            ("Menon", &bars_menon),
            ("HA", &bars_ha),
            ("HRC", &bars_hrc),
            ("Bil", &bars_bil),
        ] {
            for p in img.pixels() {
                assert!(
                    p.iter().all(|c| c.is_finite()),
                    "{pattern:?} {name}: NaN/inf на color_bars"
                );
            }
            // Вдали от 1-пиксельных границ полос (центр каждой полосы шириной ~9 px) цвет точный.
            let mid_x = size.width / 14;
            let diff = (0..3)
                .map(|c| (img.pixel(mid_x, 32)[c] - bars.pixel(mid_x, 32)[c]).abs())
                .fold(0.0_f32, f32::max);
            assert!(diff < 1e-5, "{pattern:?} {name}: искажение внутри полосы {diff}");
        }
        if pattern == BayerPattern::BGGR {
            eprintln!(
                "BGGR PSNR(dB) | Edge: Menon={:.2} HA={:.2} HRC={:.2} Bil={:.2} | Plate: Menon={:.2} HA={:.2} HRC={:.2} Bil={:.2} | Bars: Menon={:.2} HA={:.2} HRC={:.2} Bil={:.2}",
                channel_psnr(&edge, &demosaic_candidate(&edge_mosaic, DemosaicCandidate::Menon)),
                channel_psnr(&edge, &edge_ha),
                channel_psnr(&edge, &edge_hrc),
                channel_psnr(&edge, &edge_bil),
                channel_psnr(&plate, &plate_menon),
                channel_psnr(&plate, &plate_ha),
                channel_psnr(&plate, &plate_hrc),
                channel_psnr(&plate, &plate_bil),
                channel_psnr(&bars, &bars_menon),
                channel_psnr(&bars, &bars_ha),
                channel_psnr(&bars, &bars_hrc),
                channel_psnr(&bars, &bars_bil),
            );
        }
    }
}
