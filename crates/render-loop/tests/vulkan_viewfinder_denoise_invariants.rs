//! Сквозные инварианты шумодава видоискателя (сессия 09, `user/denoise/09-viewfinder-denoise.md`):
//! 1. В режиме `Off` картинка бит-в-бит совпадает с базовым путём без шумодава, а ресурсы и гироскоп = 0.
//! 2. Детали мишени (контрастные полосы 6 пкс) сохраняются, пока шум на ровном поле гасится без сдвига средних в тенях.
//! 3. Смена объектива (`LensChanged`) полностью очищает память: на кадре нового объектива нет следа яркой сцены старого.
//! 4. Статистика AWB и предложения собственного AE с включённым шумодавом (`Bilateral5x5` и `ChromaOnlyHalfRes`) совпадают с `Off`.
//! 5. Цветовые приборы (`ColorScopes`) измеряют уже очищенную картинку видоискателя вплоть до точного совпадения счётчиков.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod denoise_rig;
mod scope_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use denoise_model::MemoryResetCause;
use gpu_vulkan::live_objects::LiveObjectKind;
use render_loop::backend::DisplayBackend;
use render_loop::config::{RenderLoopConfig, ScopesConfig, ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use render_loop::ui_overlay::{UiOverlayCommand, UiOverlayOutcome};
use render_loop::viewfinder::{ScopeResources, ViewfinderCommand, ViewfinderPreviewScale};
use scope_contract::{ScopeIntent, ScopeKind, ScopeScan, VectorscopeAxes};
use scope_model::{HorizontalOrder, ResolvedScope, ScopeRule, ShownCodes, accumulate};

use denoise_rig::{
    DenoiseBench, FakeMotionSource, FrameSpec, OfferOptions, measure_patch_normalized, render_config, rms_luma_diff,
};
use scope_rig::{FRAMES_TO_FLUSH_SLOTS, IdleSource, request_with_scan, small_model};

const FLAT_X_FRAC: (f32, f32) = (0.45, 0.71);
const FLAT_Y_FRAC: (f32, f32) = (0.16, 0.46);
const DARK_X_FRAC: (f32, f32) = (0.09, 0.29);
const DARK_Y_FRAC: (f32, f32) = (0.66, 0.84);
/// Мишень полос `(x_buf 64..160, y_buf 260..340)` в повёрнутом на 90° экране `384×512`:
/// `x_u = 383 - y_buf in 44..124 (0.115..0.323)`, `y_u = x_buf in 64..160 (0.125..0.3125)`.
const DETAIL_X_FRAC: (f32, f32) = (0.14, 0.29);
const DETAIL_Y_FRAC: (f32, f32) = (0.15, 0.29);

fn live_pipeline_objects(bench: &DenoiseBench) -> usize {
    let live = bench.backend.context().live_objects();
    [
        LiveObjectKind::Pipeline,
        LiveObjectKind::PipelineLayout,
        LiveObjectKind::ShaderModule,
        LiveObjectKind::DescriptorSetLayout,
    ]
    .into_iter()
    .map(|kind| live.count(kind))
    .sum()
}

fn settle_denoise(bench: &DenoiseBench) {
    bench.backend.context().wait_idle().expect("wait_idle");
}

#[test]
fn off_mode_is_bit_exact_with_baseline_and_allocates_zero_resources() {
    let cfg = render_config(
        ViewfinderDenoiseMode::Off,
        ViewfinderDenoiseAlignment::GyroAndImage,
        ViewfinderPreviewScale::ScreenSize,
    );
    let motion = FakeMotionSource::new(true);
    let Some(mut off_bench) = DenoiseBench::start(&cfg, Some(Arc::clone(&motion)), true) else {
        return;
    };
    let mut base_bench = DenoiseBench::start_without_denoise_runtime(&cfg).expect("GPU");

    for seed in 1..=4_u64 {
        let opts = OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        };
        off_bench.push_next_frame(opts);
        base_bench.push_next_frame(opts);
    }

    let off_diag = off_bench.diag().denoise;
    assert_eq!(off_diag.denoise_gpu_bytes, 0);
    assert_eq!(off_diag.alignment_gpu_bytes, 0);
    assert_eq!(motion.active_gyro_subscriptions(), 0);

    let off_img = off_bench.read_image();
    let base_img = base_bench.read_image();
    assert_eq!(
        off_img.pixels, base_img.pixels,
        "в режиме Off картинка обязана совпадать бит-в-бит с базовым путём без шумодава"
    );

    off_bench.finish();
    base_bench.finish();
}

#[test]
fn detail_target_preserved_while_flat_and_shadow_means_hold() {
    let run_mode = |mode, add_noise, count| {
        let motion = FakeMotionSource::new(true);
        let mut bench = DenoiseBench::start(
            &render_config(
                mode,
                ViewfinderDenoiseAlignment::GyroAndImage,
                ViewfinderPreviewScale::ScreenSize,
            ),
            Some(motion),
            true,
        )?;
        for seed in 1..=count {
            bench.push_next_frame(OfferOptions {
                spec: FrameSpec {
                    seed,
                    detail_bars: true,
                    add_noise,
                    ..FrameSpec::default()
                },
                ..OfferOptions::default()
            });
        }
        let img = bench.read_image();
        bench.finish();
        Some(img)
    };

    let Some(off_img) = run_mode(ViewfinderDenoiseMode::Off, true, 6) else {
        return;
    };
    let bil_img = run_mode(ViewfinderDenoiseMode::Bilateral5x5, true, 6).expect("GPU");
    let chroma_img = run_mode(ViewfinderDenoiseMode::ChromaOnlyHalfRes, true, 6).expect("GPU");
    let clean_img = run_mode(ViewfinderDenoiseMode::Off, false, 1).expect("GPU");

    let off_flat = measure_patch_normalized(&off_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let bil_flat = measure_patch_normalized(&bil_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let chroma_flat = measure_patch_normalized(&chroma_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    assert!(
        bil_flat.std_luma < off_flat.std_luma * 0.60 && bil_flat.std_chroma < off_flat.std_chroma * 0.55,
        "Bilateral5x5 должен резко гасить шум на ровном поле: off=({}, {}), bil=({}, {})",
        off_flat.std_luma,
        off_flat.std_chroma,
        bil_flat.std_luma,
        bil_flat.std_chroma
    );
    assert!(
        chroma_flat.std_chroma < off_flat.std_chroma * 0.65,
        "ChromaOnlyHalfRes должен гасить цветной шум: off={}, chroma={}",
        off_flat.std_chroma,
        chroma_flat.std_chroma
    );
    assert!((bil_flat.mean_luma - off_flat.mean_luma).abs() <= 0.015);

    let off_dark = measure_patch_normalized(&off_img, DARK_X_FRAC, DARK_Y_FRAC);
    let bil_dark = measure_patch_normalized(&bil_img, DARK_X_FRAC, DARK_Y_FRAC);
    assert!(
        (bil_dark.mean_luma - off_dark.mean_luma).abs() <= 0.015,
        "среднее в тенях не должно уезжать: off={}, bil={}",
        off_dark.mean_luma,
        bil_dark.mean_luma
    );

    let clean_detail = measure_patch_normalized(&clean_img, DETAIL_X_FRAC, DETAIL_Y_FRAC);
    let bil_detail = measure_patch_normalized(&bil_img, DETAIL_X_FRAC, DETAIL_Y_FRAC);
    assert!(
        bil_detail.std_luma >= clean_detail.std_luma * 0.72,
        "контрастные полосы мишени должны оставаться резкими: clean={}, bil={}",
        clean_detail.std_luma,
        bil_detail.std_luma
    );
    let bil_detail_rms = rms_luma_diff(&bil_img, &clean_img, DETAIL_X_FRAC, DETAIL_Y_FRAC);
    let off_detail_rms = rms_luma_diff(&off_img, &clean_img, DETAIL_X_FRAC, DETAIL_Y_FRAC);
    assert!(
        bil_detail_rms < off_detail_rms,
        "на мишени деталей ошибка против чистого кадра с шумодавом должна быть ниже, чем без него: bil={bil_detail_rms}, off={off_detail_rms}"
    );
}

#[test]
fn lens_change_leaves_zero_pixel_trace_of_previous_lens() {
    let cfg = render_config(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroAndImage,
        ViewfinderPreviewScale::ScreenSize,
    );
    let motion_sw = FakeMotionSource::new(true);
    let Some(mut switched) = DenoiseBench::start(&cfg, Some(motion_sw), true) else {
        return;
    };
    for seed in 1..=4_u64 {
        switched.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                flat_override: Some(0.80),
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }

    let cam3_opts = OfferOptions {
        spec: FrameSpec {
            seed: 99,
            flat_override: Some(0.12),
            ..FrameSpec::default()
        },
        ..OfferOptions::default()
    };
    switched.restart_stream_on_camera("3");
    switched.push_next_frame(cam3_opts);
    let switched_diag = switched.diag().denoise;
    assert_eq!(switched_diag.last_reset_cause, Some(MemoryResetCause::LensChanged));
    let switched_img = switched.read_image();
    switched.finish();

    let motion_fr = FakeMotionSource::new(true);
    let mut fresh = DenoiseBench::start(&cfg, Some(motion_fr), true).expect("GPU");
    fresh.restart_stream_on_camera("3");
    fresh.push_next_frame(cam3_opts);
    let fresh_img = fresh.read_image();
    fresh.finish();

    let switched_flat = measure_patch_normalized(&switched_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let fresh_flat = measure_patch_normalized(&fresh_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    assert!(
        (switched_flat.mean_luma - fresh_flat.mean_luma).abs() <= 0.015,
        "после LensChanged средняя не должна нести яркую сцену старого объектива: switched={}, fresh={}",
        switched_flat.mean_luma,
        fresh_flat.mean_luma
    );
    let rms = rms_luma_diff(&switched_img, &fresh_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    assert!(
        rms <= 0.02,
        "разница с чистым кадром новой камеры слишком велика (остался шлейф старой?): rms={rms}"
    );
}

#[test]
fn ae_and_awb_statistics_match_baseline_with_denoise_enabled() {
    let run_metering = |mode| {
        let mut cfg: RenderLoopConfig = render_config(
            mode,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        );
        cfg.viewfinder.auto_exposure.statistics_every_n_frames = 1;
        let motion = FakeMotionSource::new(true);
        let mut bench = DenoiseBench::start(&cfg, Some(motion), true)?;
        for seed in 1..=6_u64 {
            bench.push_next_frame(OfferOptions {
                spec: FrameSpec {
                    seed,
                    ..FrameSpec::default()
                },
                ..OfferOptions::default()
            });
        }
        for _ in 0..FRAMES_TO_FLUSH_SLOTS {
            bench.present_recompose();
        }
        settle_denoise(&bench);

        let diag = bench.diag();
        let ae_published = diag.auto_exposure.expect("AE включён").counters.proposals_published;
        assert!(ae_published >= 1, "{mode:?}: предложений AE нет");
        let awb = bench.awb_reader.latest().expect("статистика AWB опубликована");
        let ae = bench.ae_proposals.latest().expect("предложение AE опубликовано").1;
        assert_eq!(awb.frame.sequence, 5, "{mode:?}: ожидался последний кадр #5 (0..=5)");
        bench.finish();
        Some((awb, ae))
    };

    let Some((off_awb, off_ae)) = run_metering(ViewfinderDenoiseMode::Off) else {
        return;
    };
    for mode in [
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseMode::ChromaOnlyHalfRes,
    ] {
        let (awb, ae) = run_metering(mode).expect("GPU");
        assert_eq!(awb.statistics.grid(), off_awb.statistics.grid());
        for (idx, (tile, off_tile)) in awb
            .statistics
            .tiles()
            .iter()
            .zip(off_awb.statistics.tiles().iter())
            .enumerate()
        {
            assert_eq!(tile.used_cells, off_tile.used_cells, "{mode:?} tile {idx}");
            assert_eq!(tile.saturated_cells, off_tile.saturated_cells, "{mode:?} tile {idx}");
            let norm = 1.0 / (f64::from(tile.used_cells.max(1)) * 4095.0);
            let dr = (f64::from(tile.sum_r) - f64::from(off_tile.sum_r)).abs() * norm;
            let dg = (f64::from(tile.sum_g) - f64::from(off_tile.sum_g)).abs() * (0.5 * norm);
            let db = (f64::from(tile.sum_b) - f64::from(off_tile.sum_b)).abs() * norm;
            assert!(
                dr <= 1e-3 && dg <= 1e-3 && db <= 1e-3,
                "{mode:?} tile {idx}: AWB уехал после шумодава: dr={dr}, dg={dg}, db={db}"
            );
        }
        let ev_diff = ae.target.ev_above(off_ae.target).abs();
        assert!(
            ev_diff <= 0.02,
            "{mode:?}: предложение AE сдвинулось относительно Off на {ev_diff} EV"
        );
    }
}

#[test]
fn color_scopes_measure_denoised_viewfinder_image() {
    let mut cfg = render_config(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroAndImage,
        ViewfinderPreviewScale::ScreenSize,
    );
    cfg.viewfinder.scopes = ScopesConfig {
        every_nth_frame: 1,
        model: small_model(),
        ..ScopesConfig::default()
    };
    let motion = FakeMotionSource::new(true);
    let Some(mut bench) = DenoiseBench::start(&cfg, Some(motion), true) else {
        return;
    };
    assert_eq!(
        bench
            .backend
            .apply_ui_overlay_command(UiOverlayCommand::Install(Box::new(IdleSource))),
        UiOverlayOutcome::Applied
    );

    bench.push_next_frame(OfferOptions::default());
    settle_denoise(&bench);
    let baseline = live_pipeline_objects(&bench);

    let scope = request_with_scan(
        ScopeKind::Waveform,
        VectorscopeAxes::YCbCrBt709,
        ScopeScan::Upright,
        160,
        96,
    );
    bench.apply(ViewfinderCommand::Scopes(ScopeIntent::Show(scope)));

    let model = small_model();
    for seed in 2..=6_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
        settle_denoise(&bench);
        let gpu_counters = bench
            .backend
            .read_scope_counters()
            .expect("чтение счётчиков")
            .expect("счётчики приборов");
        let image = bench.read_image();
        let shown = ShownCodes::from_display_rgba(image.width, image.height, &image.pixels, HorizontalOrder::AsStored)
            .expect("коды");
        let rule = ResolvedScope::resolve(&scope, &model, isp_model::image::DisplayGamut::Srgb).expect("правило");
        let expected = accumulate(
            &shown,
            rule.planned_samples(shown.width(), shown.height(), &model).steps(),
            &rule as &dyn ScopeRule,
        )
        .expect("эталон");
        assert_eq!(gpu_counters, expected, "кадр {seed}: прибор измерил очищенную картинку");
    }
    assert!(
        bench.diag().denoise.frames_folded >= 3,
        "шумодав должен активно складывать кадры на приборе: {:?}",
        bench.diag().denoise
    );

    bench.apply(ViewfinderCommand::Scopes(ScopeIntent::Hide));
    for _ in 0..FRAMES_TO_FLUSH_SLOTS {
        bench.present_recompose();
    }
    settle_denoise(&bench);

    let hidden = bench.diag().scopes;
    assert_eq!(hidden.residency.resources, ScopeResources::Absent);
    assert_eq!(live_pipeline_objects(&bench), baseline);
    bench.finish();
}
