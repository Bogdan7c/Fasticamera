//! Интеграционные тесты групп `video_chain_16b`, `video_lut_parity` и ворот `color_lut_video` (сессия `16b`):
//! * каталоги и сводки logcat укладываются в 4000-байтовый бюджет;
//! * все строки `video_chain_16b` и `video_lut_parity` выполняются на GPU (RADV) с 0 компиляций в кадре,
//!   ненулевой памятью `video_fast_isp`, прохождением всех `PairGate` и 0 утечек объектов Vulkan;
//! * ворота `cl_lut65_2_ha` и `cl_lut65_2_ha_fused` (`<= 60` кодов) проходят на RADV с 0 утечек.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use camera_contract::capabilities::{ColorCalibrationSet, Matrix3x3, Rational, RawSupport, ReferenceIlluminant};
use camera_contract::catalog::CameraCatalog;
use camera_contract::fixtures::{front_camera, main_wide_camera, ultra_wide_camera};
use camera_core::role_classifier::classify_catalog;
use fasticamera::camera_screen_config::CameraScreenConfig;
use fasticamera::device_config::DeviceConfig;
use fasticamera::lens_shading_profile::embedded_lens_shading;
use fasticamera::look_service::LookHandle;
use fasticamera::look_startup::catalog_environment;
use fasticamera::saturation_bench::catalog::{WorkloadGroup, expand_name, group_entries};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::inputs::{
    InputSources, ProductInputs, SensorSource, gather_inputs, sensor_from_catalog,
};
use fasticamera::saturation_bench::report::{RowOutcome, WorkloadRow};
use fasticamera::saturation_bench::spatial_stage::DenoiseStageFactory;
use fasticamera::saturation_bench::summary::{summary_budget_bytes, worst_case_summary_bytes};
use isp_model::color::chromaticity::Chromaticity;
use look_presets::PresetStoreConfig;
use render_loop::config::RenderLoopConfig;
use saturation_stage_support::{gpu_context_or_skip, run_entries_with, run_entries_with_inputs};

fn digest_note(row: &WorkloadRow) -> Option<&str> {
    match row.digest.as_ref()? {
        DigestOutcome::Computed { frame_note, .. } => frame_note.as_deref(),
        DigestOutcome::Unavailable { reason } => Some(reason.as_str()),
    }
}

#[test]
fn video_16b_catalogs_and_summaries_fit_logcat_budget() {
    let vc = expand_name("video_chain_16b").expect("группа video_chain_16b существует");
    let vc_names: Vec<&str> = vc.iter().map(|e| e.name).collect();
    assert_eq!(
        vc_names,
        vec![
            "vc16b_4k_isp_only",
            "vc16b_4k_isp_stab",
            "vc16b_4k60_full",
            "vc16b_4k30_full",
            "vc16b_1080p_full",
            "vc16b_4k_isp_only_again",
        ]
    );

    let vlp = expand_name("video_lut_parity").expect("группа video_lut_parity существует");
    let vlp_names: Vec<&str> = vlp.iter().map(|e| e.name).collect();
    assert_eq!(
        vlp_names,
        vec![
            "vlp_agx_exact",
            "vlp_agx_dual65",
            "vlp_aces_exact",
            "vlp_aces_dual65",
            "vlp_filmic_exact",
            "vlp_filmic_dual65",
            "vlp_legacy_exact",
            "vlp_legacy_dual65",
        ]
    );

    let vpa = expand_name("video_product_areas").expect("группа video_product_areas существует");
    let vpa_names: Vec<&str> = vpa.iter().map(|e| e.name).collect();
    // Пары «до» (`vp_before_*`) и «после» (`vp_*`) на одном режиме идут подряд.
    assert_eq!(
        vpa_names,
        vec![
            "vp_before_4k60_off",
            "vp_4k30_off",
            "vp_4k60_off_before_exact",
            "vp_4k60_off",
            "vp_before_4k60_action",
            "vp_4k60_standard",
            "vp_4k60_action",
            "vp_before_4k30_horizon",
            "vp_4k30_horizon",
            "vp_before_1080p60_off",
            "vp_1080p60_off",
            "vp_before_1080p60_standard",
            "vp_1080p60_standard",
            "vp_before_1080p60_horizon",
            "vp_1080p60_horizon",
            "vp_before_720p60_horizon",
            "vp_720p60_horizon",
        ]
    );

    for (label, entries) in [
        ("video_chain_16b", vc),
        ("video_lut_parity", vlp),
        ("video_product_areas", vpa),
    ] {
        let worst = worst_case_summary_bytes(&entries);
        assert!(
            worst <= summary_budget_bytes(),
            "{label}: сводка {worst} > бюджета {}",
            summary_budget_bytes()
        );
    }
}

#[test]
fn video_chain_16b_and_video_lut_parity_run_cleanly_on_gpu_with_gates_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    for (label, group) in [
        ("video_chain_16b", WorkloadGroup::VideoChain16b),
        ("video_lut_parity", WorkloadGroup::VideoLutParity),
        ("video_product_areas", WorkloadGroup::VideoProductAreas),
    ] {
        let entries = group_entries(group);
        let summary = run_entries_with(&context, &entries, 120, Box::new(DenoiseStageFactory));
        assert_eq!(summary.rows.len(), entries.len(), "{label}");

        for row in &summary.rows {
            assert_eq!(
                row.verdict_word(),
                "ok",
                "{label} строка {} провалилась: verdict={}, violation={:?}, outcome={:?}",
                row.name,
                row.verdict_word(),
                row.violation(),
                row.outcome,
            );
            assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
            assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
            let mem = row.extras.gpu_memory.as_ref().expect("ожидается gpu_memory");
            assert!(
                mem.parts().iter().any(|p| p.label == "video_fast_isp" && p.bytes > 0),
                "{} должна отчитываться о памяти video_fast_isp: {:?}",
                row.name,
                mem.parts()
            );
            if let RowOutcome::Measured { ref measurement } = row.outcome {
                eprintln!(
                    "[{label}] {}: frame_cost_ms={:?}, measured={}, passes={:?}, pair_gate={:?}, diff_note={:?}, mem_total={} B",
                    row.name,
                    measurement.frame_cost_ms,
                    measurement.measured_frames,
                    measurement
                        .passes
                        .iter()
                        .map(|p| (p.label, p.p95_ms))
                        .collect::<Vec<_>>(),
                    row.extras.pair_gate,
                    digest_note(row),
                    mem.total_bytes(),
                );
            }
        }
    }

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в video_chain_16b/video_lut_parity"
    );
}

#[test]
fn color_lut_video_tightened_gates_pass_cleanly_on_gpu() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let entries = group_entries(WorkloadGroup::ColorLutVideo);
    let summary = run_entries_with(&context, &entries, 150, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), entries.len());

    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "color_lut_video {} провалилась: verdict={}, violation={:?}, pair_gate={:?}, note={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.extras.pair_gate,
            digest_note(row),
        );
        if let RowOutcome::Measured { ref measurement } = row.outcome {
            eprintln!(
                "[color_lut_video] {}: frame_cost_ms={:?}, pair_gate={:?}, diff_note={:?}",
                row.name,
                measurement.frame_cost_ms,
                row.extras.pair_gate,
                digest_note(row),
            );
        }
    }

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в color_lut_video"
    );
}

fn rat_matrix(values: [f64; 9]) -> Matrix3x3 {
    const DENOM: i32 = 1_280_000;
    Matrix3x3(values.map(|v| Rational {
        numerator: (v * f64::from(DENOM)).round() as i32,
        denominator: DENOM,
    }))
}

fn oneplus11_shaded_inputs() -> ProductInputs {
    let render = RenderLoopConfig::default();
    let look = LookHandle::in_memory(&PresetStoreConfig::default(), &catalog_environment(&render)).expect("библиотека");
    let screen = CameraScreenConfig::default();
    let calibrations = embedded_lens_shading(&DeviceConfig {
        make: Some("OnePlus".to_owned()),
        model: Some("CPH2447".to_owned()),
    })
    .expect("профиль виньетирования OnePlus 11");
    let mut inputs = gather_inputs(&InputSources {
        engine_status: None,
        lens_shading: &calibrations,
        render_config: &render,
        look: Some(&look),
        screen: &screen,
    });
    let mut wide = main_wide_camera();
    let forward = rat_matrix([
        0.4375, 0.3828125, 0.140625, 0.21875, 0.71875, 0.0625, 0.015625, 0.09375, 0.7109375,
    ]);
    if let RawSupport::Supported(raw) = &mut wide.capabilities.raw {
        raw.color_calibration = vec![
            ColorCalibrationSet {
                illuminant: ReferenceIlluminant::D65,
                color_matrix: rat_matrix([
                    0.9848, -0.3684, -0.1011, -0.2682, 1.1295, 0.1152, 0.0588, 0.0403, 0.5348,
                ]),
                forward_matrix: forward,
                calibration_transform: rat_matrix([1.0078125, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0078125]),
            },
            ColorCalibrationSet {
                illuminant: ReferenceIlluminant::StandardA,
                color_matrix: rat_matrix([1.9084, -1.3277, 0.1113, -0.2221, 1.1645, 0.2236, 0.141, -0.0884, 0.8508]),
                forward_matrix: forward,
                calibration_transform: rat_matrix([0.9921875, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.9765625]),
            },
        ];
    }
    let catalog: CameraCatalog = classify_catalog(
        vec![wide, ultra_wide_camera(), front_camera()],
        &camera_core::config::CameraEngineConfig::default().roles,
    )
    .expect("каталог камер OnePlus 11")
    .catalog;
    let (sensor, source, _) = sensor_from_catalog(&catalog, &calibrations).expect("сенсор камеры 2 с виньетированием");
    assert_eq!(
        source,
        SensorSource::Engine {
            camera: "2".to_owned(),
            lens_shading_calibrated: true,
        },
        "как на телефоне: камера 2 с картой теней CPH2447"
    );
    inputs.neutral = sensor
        .color_profile()
        .neutral_for_white(Chromaticity::D65)
        .expect("нейтраль D65");
    inputs.sensor = sensor;
    inputs.sensor_source = source;
    inputs
}

#[test]
fn video_lut_parity_passes_with_oneplus11_lens_shading() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let label = "video_lut_parity_oneplus11";
    let entries = group_entries(WorkloadGroup::VideoLutParity);
    let summary = run_entries_with_inputs(
        &context,
        oneplus11_shaded_inputs(),
        &entries,
        120,
        Box::new(DenoiseStageFactory),
    );
    assert_eq!(summary.rows.len(), entries.len(), "{label}");

    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "{label} строка {} провалилась: verdict={}, violation={:?}, pair_gate={:?}, note={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.extras.pair_gate,
            digest_note(row),
        );
        assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
        if let RowOutcome::Measured { ref measurement } = row.outcome {
            eprintln!(
                "[{label}] {}: frame_cost_ms={:?}, pair_gate={:?}, diff_note={:?}",
                row.name,
                measurement.frame_cost_ms,
                row.extras.pair_gate,
                digest_note(row),
            );
        }
    }

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в shaded video_lut_parity"
    );
}

#[test]
fn video_stab_07_runs_cleanly_with_warp_and_bit_exact_baseline() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let entries = group_entries(WorkloadGroup::VideoStab07);
    assert_eq!(entries.len(), 6);
    assert!(worst_case_summary_bytes(&entries) <= summary_budget_bytes());

    let summary = run_entries_with(&context, &entries, 120, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), entries.len());

    let mut image_digests = std::collections::HashMap::new();
    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "video_stab_07 строка {} провалилась: verdict={}, violation={:?}, outcome={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.outcome,
        );
        assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
        let mem = row.extras.gpu_memory.as_ref().expect("gpu_memory");
        assert!(
            mem.parts().iter().any(|p| p.label == "video_fast_isp" && p.bytes > 0),
            "{}: ожидается память video_fast_isp",
            row.name
        );
        if let Some(DigestOutcome::Computed { parts, .. }) = row.digest.as_ref()
            && let Some(img) = parts.iter().find(|p| p.label == "image")
        {
            image_digests.insert(row.name, img.digest.clone());
        }
        if let RowOutcome::Measured { ref measurement } = row.outcome {
            eprintln!(
                "[video_stab_07] {}: frame_cost_ms={:?}, passes={:?}, pair_gate={:?}",
                row.name,
                measurement.frame_cost_ms,
                measurement
                    .passes
                    .iter()
                    .map(|p| (p.label, p.p95_ms))
                    .collect::<Vec<_>>(),
                row.extras.pair_gate,
            );
        }
    }

    // Неварповый эталон и варп с поворотом должны дать разные изображения, а повторный эталон — точное совпадение.
    assert_ne!(
        image_digests.get("vs07_4k_isp_only"),
        image_digests.get("vs07_4k_isp_warp"),
        "GPU WarpGrid должен менять выходной кадр относительно vs07_4k_isp_only"
    );
    assert_eq!(
        image_digests.get("vs07_4k_isp_only"),
        image_digests.get("vs07_4k_isp_only_again"),
        "повторный прогон vs07_4k_isp_only обязан быть BitExact"
    );

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в video_stab_07"
    );
}
