#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "ручной прогон сверки на настоящих сериях с телефона"
)]

mod support;

use std::path::PathBuf;
use std::time::Instant;

use camera_motion::image_align::{LumaPyramid, MosaicOrigin, MosaicView, align as cpu_align};
use camera_motion::{ImageAlignConfig, ImageFailure, MotionConfig, TargetToReference};
use motion_vulkan::{AlignmentSchedule, GpuImageAligner, MotionVulkanError, PyramidInput};
use noise_calibration::index::parse_index;
use noise_calibration::raw10::unpack_region;
use raw_series::SeriesReader;

use support::{gpu_context_or_skip, worst_corner_diff};

fn captures_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/bogdan".to_owned());
    PathBuf::from(home).join("fasticamera-captures/raw-series")
}

#[test]
#[ignore = "требует локальные серии ~/fasticamera-captures/raw-series"]
fn gpu_matches_cpu_on_real_raw_series() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let root = captures_root();
    let index_text = std::fs::read_to_string(root.join("INDEX.tsv")).expect("INDEX.tsv читается");
    let entries = parse_index(&index_text, &root.join("INDEX.tsv")).expect("INDEX.tsv разобран");

    // Берём до 8 полных (`full_frame`) серий с текстурой/движением (пропускаем lens_covered и flat_field).
    let mut selected = Vec::new();
    for entry in entries {
        if entry.kind == "full_frame"
            && !entry.scene.contains("lens_covered")
            && !entry.scene.contains("flat_field")
            && root.join(&entry.series_id).is_dir()
        {
            selected.push(entry);
            if selected.len() >= 8 {
                break;
            }
        }
    }
    assert!(
        !selected.is_empty(),
        "не нашли full_frame серий на диске в {}",
        root.display()
    );

    let mut aligner = GpuImageAligner::new(&context, 1).unwrap();
    let mut all_diffs_ctf = Vec::new();
    let mut all_diffs_full = Vec::new();
    let mut total_pairs = 0_usize;
    let mut refusal_matches = 0_usize;
    let mut refusal_mismatches = 0_usize;

    for entry in &selected {
        let mut reader = SeriesReader::open(&root.join(&entry.series_id)).unwrap();
        let manifest = reader.manifest().clone();
        let written = reader.written_frames().to_vec();
        let passport = manifest.stream.into_passport().unwrap();
        let valid = passport.valid_area;
        let region_idx = manifest
            .regions
            .iter()
            .position(|r| {
                r.rect.left <= valid.left
                    && r.rect.top <= valid.top
                    && r.rect.left + r.rect.size.width >= valid.left + valid.size.width
                    && r.rect.top + r.rect.size.height >= valid.top + valid.size.height
            })
            .unwrap_or(0);
        let static_black = passport.static_levels.black_level_pattern.map(|v| v as f32);

        let pairs = written.len().saturating_sub(1).min(8);
        let mut series_diffs = Vec::new();
        let mut series_gpu_ms = Vec::new();

        for i in 0..pairs {
            let f0 = &written[i];
            let f1 = &written[i + 1];
            let r0 = &reader.read_frame(f0.index).unwrap().regions[region_idx];
            let r1 = &reader.read_frame(f1.index).unwrap().regions[region_idx];
            let s0 = unpack_region(r0).unwrap();
            let s1 = unpack_region(r1).unwrap();
            let (w, h) = (r0.rect.size.width & !1, r0.rect.size.height & !1);
            let min_side = w.min(h);
            let cfg = ImageAlignConfig {
                levels: if min_side >= 1024 { 6 } else { 4 },
                ..MotionConfig::default().image
            };
            let origin = MosaicOrigin {
                left: r0.rect.left,
                top: r0.rect.top,
            };
            let b0 = f0
                .capture
                .details()
                .and_then(|d| d.color.dynamic_black_level)
                .unwrap_or(static_black);
            let b1 = f1
                .capture
                .details()
                .and_then(|d| d.color.dynamic_black_level)
                .unwrap_or(static_black);
            let v0 = MosaicView {
                samples: &s0,
                width: w,
                height: h,
                row_stride: r0.rect.size.width,
                black_level: b0,
                origin,
            };
            let v1 = MosaicView {
                samples: &s1,
                width: w,
                height: h,
                row_stride: r1.rect.size.width,
                black_level: b1,
                origin,
            };
            let cpu_ref = LumaPyramid::from_mosaic(v0, &cfg).unwrap();
            let cpu_tgt = LumaPyramid::from_mosaic(v1, &cfg).unwrap();
            let cpu_res = cpu_align(&cpu_ref, &cpu_tgt, &TargetToReference::IDENTITY, &cfg);

            let t0 = Instant::now();
            let gpu_ref = aligner
                .build_pyramid_blocking(PyramidInput::UnpackedU16(v0), &cfg)
                .unwrap();
            let gpu_tgt = aligner
                .build_pyramid_blocking(PyramidInput::UnpackedU16(v1), &cfg)
                .unwrap();
            let ctf_res = aligner.align_blocking(
                &gpu_ref,
                &gpu_tgt,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine,
            );
            let gpu_ms = t0.elapsed().as_secs_f64() * 1_000.0;
            series_gpu_ms.push(gpu_ms);
            let full_res = aligner.align_blocking(
                &gpu_ref,
                &gpu_tgt,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::FullTwoStage,
            );
            total_pairs += 1;

            match (&cpu_res, &ctf_res, &full_res) {
                (Ok(cf), Ok(gf_ctf), Ok(gf_full)) => {
                    let dc = worst_corner_diff(&cf.transform, &gf_ctf.transform, w, h, origin);
                    let df = worst_corner_diff(&cf.transform, &gf_full.transform, w, h, origin);
                    all_diffs_ctf.push(dc);
                    all_diffs_full.push(df);
                    series_diffs.push(dc);
                }
                (Err(ce), Err(MotionVulkanError::Align(ge)), _) => {
                    if std::mem::discriminant(ce) == std::mem::discriminant(ge) {
                        refusal_matches += 1;
                    } else {
                        refusal_mismatches += 1;
                    }
                }
                (Ok(_), Err(MotionVulkanError::Align(ImageFailure::TooFewInliers { .. })), _) => {
                    refusal_mismatches += 1;
                }
                _ => refusal_mismatches += 1,
            }
        }
        let max_s = series_diffs.iter().copied().fold(0.0_f64, f64::max);
        let avg_ms = if series_gpu_ms.is_empty() {
            0.0
        } else {
            series_gpu_ms.iter().sum::<f64>() / series_gpu_ms.len() as f64
        };
        println!(
            "серия={} scene={} пар={} max_diff_ctf={:.5} px gpu_avg={:.2} мс",
            entry.series_id, entry.scene, pairs, max_s, avg_ms
        );
    }

    all_diffs_ctf.sort_by(f64::total_cmp);
    all_diffs_full.sort_by(f64::total_cmp);
    let pct = |sorted: &[f64], p: usize| -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        sorted[(sorted.len() * p / 100).min(sorted.len() - 1)]
    };
    println!(
        "ИТОГО пар={total_pairs} aligned={} отказов_совп={refusal_matches} расх={refusal_mismatches} | ctf p50={:.5} p90={:.5} max={:.5} | full p50={:.5} p90={:.5} max={:.5}",
        all_diffs_ctf.len(),
        pct(&all_diffs_ctf, 50),
        pct(&all_diffs_ctf, 90),
        pct(&all_diffs_ctf, 100),
        pct(&all_diffs_full, 50),
        pct(&all_diffs_full, 90),
        pct(&all_diffs_full, 100),
    );
    assert_eq!(refusal_mismatches, 0, "расхождения отказов на реальных сериях");
    assert!(
        pct(&all_diffs_full, 50) < 0.10,
        "медиана full (1:1 с CPU) слишком велика"
    );
    assert!(pct(&all_diffs_ctf, 50) < 0.50, "медиана ctf слишком велика");
}
