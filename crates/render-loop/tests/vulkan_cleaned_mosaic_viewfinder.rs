//! Сквозные GPU-тесты разделённого пути видоискателя (`ViewfinderMosaicPath::CleanedMosaic`, сессия 08 `denoise`)
//! через настоящий `VulkanDisplayBackend` на RADV с полной validation:
//! 1. Паритет пикселей выхода `CleanedMosaic` с `Fused` и переключение `SetMosaicPath` на ходу (`Fused ↔ CleanedMosaic`).
//! 2. Статистика кадра `AwbStatisticsFeed` и контур AE работают на `CleanedMosaic`.
//! 3. Цветовые приборы (`ColorScopes`) читают живое изображение от `CleanedMosaic` (счётчики GPU == эталон `scope-model`).
//! 4. Остановка потока, возврат лизингов без утечек (`leaked_leases == 0`), 0 утечек объектов Vulkan и 0 ошибок validation.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod scope_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ScopesConfig, ViewfinderConfig};
use render_loop::viewfinder::{ScopeResources, ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderMosaicPath};
use scope_contract::{ScopeIntent, ScopeKind, ScopeScan, VectorscopeAxes};
use scope_model::{HorizontalOrder, ResolvedScope, ScopeRule, ShownCodes, accumulate};
use scope_rig::{
    FRAMES_TO_FLUSH_SLOTS, IdleSource, apply_scopes, install, pipeline_objects, scopes_of, settle, small_model,
};
use viewfinder_rig::{CellValues, ViewfinderBench, neutral_gray, reddish};
use vulkan_support::assert_no_validation_errors;

fn bluish() -> CellValues {
    CellValues {
        red: 220,
        green: 300,
        blue: 620,
    }
}

fn config_with_path(mosaic_path: ViewfinderMosaicPath) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        viewfinder: ViewfinderConfig {
            mosaic_path,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn read_image(bench: &ViewfinderBench) -> render_loop::vulkan_backend::ViewfinderReadback {
    settle(bench);
    bench
        .backend
        .read_viewfinder_image()
        .expect("чтение изображения видоискателя")
        .expect("изображение видоискателя есть")
}

#[test]
fn cleaned_mosaic_viewfinder_matches_fused_pixels_and_supports_runtime_switching() {
    let scenes = [neutral_gray(), reddish(), bluish(), neutral_gray(), reddish()];
    let Some(mut fused) = ViewfinderBench::start_with_scenes(&config_with_path(ViewfinderMosaicPath::Fused), &scenes)
    else {
        return;
    };
    let Some(mut split) =
        ViewfinderBench::start_with_scenes(&config_with_path(ViewfinderMosaicPath::CleanedMosaic), &scenes)
    else {
        return;
    };

    for step in 0..3 {
        fused.show_next_frame();
        split.show_next_frame();
        let fused_img = read_image(&fused);
        let split_img = read_image(&split);
        assert_eq!(
            (fused_img.width, fused_img.height),
            (split_img.width, split_img.height),
            "шаг {step}: размеры совпали"
        );
        let max_code_diff = fused_img
            .pixels
            .iter()
            .zip(split_img.pixels.iter())
            .flat_map(|(a, b)| (0..3).map(move |c| (a[c] - b[c]).abs() * 1023.0))
            .fold(0.0_f32, f32::max);
        assert!(
            max_code_diff <= 1.01,
            "шаг {step}: max |Δ| = {max_code_diff} кодов 10 бит между Fused и CleanedMosaic"
        );
    }

    let split_diag = split.backend.diagnostics().viewfinder.expect("диагностика");
    assert_eq!(split_diag.mosaic_path, ViewfinderMosaicPath::CleanedMosaic);
    assert_eq!(split_diag.counters.isp_record_failures, 0);

    // Переключение пути на ходу командой: Fused -> CleanedMosaic -> Fused.
    assert_eq!(
        fused
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetMosaicPath(ViewfinderMosaicPath::CleanedMosaic)),
        ViewfinderCommandOutcome::Applied
    );
    assert_eq!(
        fused
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetMosaicPath(ViewfinderMosaicPath::CleanedMosaic)),
        ViewfinderCommandOutcome::AlreadyInEffect
    );
    fused.show_next_frame();
    let fused_switched_diag = fused.backend.diagnostics().viewfinder.expect("диагностика");
    assert_eq!(fused_switched_diag.mosaic_path, ViewfinderMosaicPath::CleanedMosaic);
    assert_eq!(fused_switched_diag.counters.isp_record_failures, 0);

    assert_eq!(
        fused
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetMosaicPath(ViewfinderMosaicPath::Fused)),
        ViewfinderCommandOutcome::Applied
    );
    fused.show_next_frame();
    let fused_back_diag = fused.backend.diagnostics().viewfinder.expect("диагностика");
    assert_eq!(fused_back_diag.mosaic_path, ViewfinderMosaicPath::Fused);

    let split_context = split.backend.context().clone();
    split.finish();
    assert_no_validation_errors(&split_context);

    let fused_context = fused.backend.context().clone();
    fused.finish();
    assert_no_validation_errors(&fused_context);
}

#[test]
fn cleaned_mosaic_delivers_awb_and_ae_statistics() {
    let mut config = config_with_path(ViewfinderMosaicPath::CleanedMosaic);
    config.viewfinder.auto_exposure.statistics_every_n_frames = 2;
    let scenes = [
        neutral_gray(),
        reddish(),
        neutral_gray(),
        bluish(),
        neutral_gray(),
        reddish(),
    ];
    let Some(mut bench) = ViewfinderBench::start_with_scenes_and_auto_exposure(&config, &scenes) else {
        return;
    };

    for _ in 0..scenes.len() {
        bench.show_next_frame();
    }
    for _ in 0..FRAMES_TO_FLUSH_SLOTS {
        bench.present_one_recompose_frame();
    }
    settle(&bench);

    let diag = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("диагностика видоискателя");
    assert_eq!(diag.mosaic_path, ViewfinderMosaicPath::CleanedMosaic);
    let stats_diag = diag.statistics.expect("расписание статистики включено с AE");
    assert!(stats_diag.requested >= 3, "{stats_diag:?}");
    assert!(
        diag.counters.statistics_published >= 2,
        "статистика переднего прохода обязана публиковаться: {:?}",
        diag.counters
    );
    assert_eq!(diag.counters.statistics_discarded, 0, "{:?}", diag.counters);
    let ae = diag.auto_exposure.expect("AE включён");
    assert!(
        ae.counters.proposals_published >= 1,
        "AE получил статистику от CleanedMosaic и выпустил предложение: {ae:?}"
    );
    bench.finish();
}

#[test]
fn cleaned_mosaic_delivers_live_images_to_color_scopes() {
    let mut cfg = config_with_path(ViewfinderMosaicPath::CleanedMosaic);
    cfg.viewfinder.scopes = ScopesConfig {
        every_nth_frame: 1,
        model: small_model(),
        ..ScopesConfig::default()
    };
    let scenes = [neutral_gray(), reddish(), bluish(), neutral_gray(), reddish()];
    let Some(mut bench) = ViewfinderBench::start_with_scenes(&cfg, &scenes) else {
        return;
    };
    install(&mut bench, Box::new(IdleSource));
    // Кадр прогрева без приборов: все ленивые буферы/плоскость видоискателя уже созданы.
    bench.show_next_frame();
    settle(&bench);
    let baseline = pipeline_objects(&bench);

    let scope = scope_rig::request_with_scan(
        ScopeKind::Waveform,
        VectorscopeAxes::YCbCrBt709,
        ScopeScan::Upright,
        160,
        96,
    );
    assert_eq!(
        apply_scopes(&mut bench, ScopeIntent::Show(scope)),
        ViewfinderCommandOutcome::Applied
    );

    for step in 1..scenes.len() {
        bench.show_next_frame();
        settle(&bench);
        let gpu_counters = bench
            .backend
            .read_scope_counters()
            .expect("чтение счётчиков")
            .expect("счётчики приборов");
        let image = read_image(&bench);
        let shown = ShownCodes::from_display_rgba(image.width, image.height, &image.pixels, HorizontalOrder::AsStored)
            .expect("коды");
        let model = small_model();
        let rule = ResolvedScope::resolve(&scope, &model, isp_model::image::DisplayGamut::Srgb).expect("правило");
        let expected = accumulate(
            &shown,
            rule.planned_samples(shown.width(), shown.height(), &model).steps(),
            &rule as &dyn ScopeRule,
        )
        .expect("эталон");
        assert_eq!(
            gpu_counters, expected,
            "шаг {step}: прибор измерил картинку CleanedMosaic"
        );
    }

    assert_eq!(
        apply_scopes(&mut bench, ScopeIntent::Hide),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..FRAMES_TO_FLUSH_SLOTS {
        bench.present_one_recompose_frame();
    }
    settle(&bench);

    let hidden = scopes_of(&mut bench);
    assert_eq!(hidden.residency.resources, ScopeResources::Absent);
    assert_eq!(
        (hidden.counters.resources_created, hidden.counters.resources_released),
        (1, 1)
    );
    assert_eq!(pipeline_objects(&bench), baseline, "объекты приборов освобождены");

    bench.finish();
}
