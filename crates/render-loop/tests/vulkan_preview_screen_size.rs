//! Сквозные GPU-тесты режима превью под размер экрана (`ViewfinderPreviewScale::ScreenSize`, сессия `08c`,
//! решение `218`) через настоящий `VulkanDisplayBackend` на RADV с полной validation:
//! 1. `CleanedMosaic + ScreenSize` масштабирует выход под `display_logical`, сохраняет цветопередачу и не трогает `Fused`.
//! 2. Переключение масштаба (`FullSensor ↔ ScreenSize`) и цифровой зум (`AreaBox ↔ Native1x1`) работают без
//!    компиляций пайплайнов посреди кадра (`created_in_frame` не растёт после прогрева) и без сбоев записи.
//! 3. На уменьшенном превью работают `AwbStatisticsFeed` / AE и `ColorScopes`.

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

use camera_contract::viewfinder_crop::{ViewfinderCrop, ZoomFactor};
use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ScopesConfig, ViewfinderConfig};
use render_loop::viewfinder::{
    ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderExtent, ViewfinderMosaicPath, ViewfinderPreviewScale,
};
use scope_contract::{ScopeIntent, ScopeKind, ScopeScan, VectorscopeAxes};
use scope_model::{HorizontalOrder, ResolvedScope, ScopeRule, ShownCodes, accumulate};
use scope_rig::{FRAMES_TO_FLUSH_SLOTS, IdleSource, settle, small_model};
use shell_contract::surface::SurfaceSize;
use viewfinder_rig::{CellValues, FRAME_SIZE, TOLERANCE, ViewfinderBench, neutral_gray, reddish, reference_color};
use vulkan_support::assert_no_validation_errors;

/// Меньше прямого размера сенсора стенда (`24×32` ячеек), чтобы `ScreenSize` реально включал `AreaBox` 1.0× → `Native1x1` 2.0×.
const SMALL_SURFACE: SurfaceSize = SurfaceSize {
    width_px: 16,
    height_px: 32,
};

fn config_with(mosaic_path: ViewfinderMosaicPath, preview_scale: ViewfinderPreviewScale) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        viewfinder: ViewfinderConfig {
            mosaic_path,
            preview_scale,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn bluish() -> CellValues {
    CellValues {
        red: 220,
        green: 300,
        blue: 620,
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

fn assert_uniform_color(image: &render_loop::vulkan_backend::ViewfinderReadback, expected: [f32; 3], what: &str) {
    let worst = image
        .pixels
        .iter()
        .map(|pixel| (0..3).map(|c| (pixel[c] - expected[c]).abs()).fold(0.0_f32, f32::max))
        .fold(0.0_f32, f32::max);
    assert!(
        worst <= TOLERANCE * 1.5,
        "{what}: худшее отклонение {worst} > {}; эталон {expected:?}, первый пиксель {:?}",
        TOLERANCE * 1.5,
        image.pixels.first()
    );
}

#[test]
fn cleaned_mosaic_screen_size_scales_output_and_keeps_fused_untouched() {
    let scenes = [neutral_gray(), reddish(), bluish()];
    let full_upright = ViewfinderExtent {
        width: FRAME_SIZE.height / 2,
        height: FRAME_SIZE.width / 2,
    };

    let Some(mut fused) = ViewfinderBench::start_with_scenes(
        &config_with(ViewfinderMosaicPath::Fused, ViewfinderPreviewScale::ScreenSize),
        &scenes,
    ) else {
        return;
    };
    fused.backend.resize(SMALL_SURFACE).expect("уменьшение surface");

    let Some(mut full_split) = ViewfinderBench::start_with_scenes(
        &config_with(ViewfinderMosaicPath::CleanedMosaic, ViewfinderPreviewScale::FullSensor),
        &scenes,
    ) else {
        return;
    };
    full_split.backend.resize(SMALL_SURFACE).expect("уменьшение surface");

    let Some(mut scaled_split) = ViewfinderBench::start_with_scenes(
        &config_with(ViewfinderMosaicPath::CleanedMosaic, ViewfinderPreviewScale::ScreenSize),
        &scenes,
    ) else {
        return;
    };
    scaled_split.backend.resize(SMALL_SURFACE).expect("уменьшение surface");

    for (step, &scene) in scenes.iter().enumerate() {
        fused.show_next_frame();
        full_split.show_next_frame();
        scaled_split.show_next_frame();

        let fused_diag = fused.backend.diagnostics().viewfinder.expect("диагностика Fused");
        let full_diag = full_split
            .backend
            .diagnostics()
            .viewfinder
            .expect("диагностика FullSensor");
        let scaled_diag = scaled_split
            .backend
            .diagnostics()
            .viewfinder
            .expect("диагностика ScreenSize");

        assert_eq!(fused_diag.preview_scale, ViewfinderPreviewScale::ScreenSize);
        assert_eq!(
            fused_diag.output_extent,
            Some(full_upright),
            "шаг {step}: Fused всегда остаётся в полном разрешении сенсора"
        );
        assert_eq!(
            full_diag.output_extent,
            Some(full_upright),
            "шаг {step}: FullSensor сохраняет полное разрешение сенсора"
        );

        let scaled_extent = scaled_diag.output_extent.expect("выход ScreenSize");
        assert!(
            scaled_extent.width < full_upright.width && scaled_extent.height < full_upright.height,
            "шаг {step}: ожидалось уменьшенное превью вместо {full_upright:?}, получено {scaled_extent:?}"
        );
        assert!(
            scaled_extent.width <= SMALL_SURFACE.width_px && scaled_extent.height <= SMALL_SURFACE.height_px,
            "шаг {step}: превью {scaled_extent:?} не должно превышать логический экран {SMALL_SURFACE:?}"
        );
        assert_eq!(scaled_diag.counters.isp_record_failures, 0);

        let expected = reference_color(&scaled_split.passport, scene);
        let scaled_img = read_image(&scaled_split);
        assert_eq!(
            (scaled_img.width, scaled_img.height),
            (scaled_extent.width, scaled_extent.height)
        );
        assert_uniform_color(&scaled_img, expected, &format!("ScreenSize шаг {step}"));
    }

    let c1 = fused.backend.context().clone();
    fused.finish();
    assert_no_validation_errors(&c1);
    let c2 = full_split.backend.context().clone();
    full_split.finish();
    assert_no_validation_errors(&c2);
    let c3 = scaled_split.backend.context().clone();
    scaled_split.finish();
    assert_no_validation_errors(&c3);
}

#[test]
fn screen_size_switches_scale_and_zoom_without_frame_pipeline_compiles() {
    let scenes = [
        neutral_gray(),
        reddish(),
        neutral_gray(),
        reddish(),
        bluish(),
        neutral_gray(),
    ];
    let Some(mut bench) = ViewfinderBench::start_with_scenes(
        &config_with(ViewfinderMosaicPath::CleanedMosaic, ViewfinderPreviewScale::FullSensor),
        &scenes,
    ) else {
        return;
    };
    bench.backend.resize(SMALL_SURFACE).expect("уменьшение surface");

    let full_upright = ViewfinderExtent {
        width: FRAME_SIZE.height / 2,
        height: FRAME_SIZE.width / 2,
    };

    // Шаг 0: прогрев в FullSensor.
    bench.show_next_frame();
    let d0 = bench.backend.diagnostics().viewfinder.expect("диагностика");
    assert_eq!(d0.output_extent, Some(full_upright));

    // Переключение в ScreenSize на лету: повторная команда должна вернуть AlreadyInEffect.
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetPreviewScale(ViewfinderPreviewScale::ScreenSize)),
        ViewfinderCommandOutcome::Applied
    );
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetPreviewScale(ViewfinderPreviewScale::ScreenSize)),
        ViewfinderCommandOutcome::AlreadyInEffect
    );
    bench.show_next_frame();
    let d1 = bench.backend.diagnostics().viewfinder.expect("диагностика ScreenSize");
    assert_eq!(d1.preview_scale, ViewfinderPreviewScale::ScreenSize);
    assert_eq!(d1.output_extent, Some(ViewfinderExtent { width: 16, height: 21 }));
    assert_eq!(d1.counters.isp_record_failures, 0);

    // Фиксируем число скомпилированных в кадре вариантов после прогрева AreaBox.
    let compiled_after_area_warmup = d1.pipeline_variants.created_in_frame;

    // Зум 2.0×: crop_upright = 12×16 <= 16×32 => бесшовный переход на Native1x1 (без AreaBox-усреднения).
    let zoom_2x = ViewfinderCrop {
        zoom: ZoomFactor::new(2.0).expect("валидный зум 2.0"),
        ..ViewfinderCrop::FULL_SENSOR
    };
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetCrop(zoom_2x)),
        ViewfinderCommandOutcome::Applied
    );
    bench.show_next_frame();
    let d2 = bench.backend.diagnostics().viewfinder.expect("диагностика zoom 2.0×");
    assert_eq!(d2.output_extent, Some(ViewfinderExtent { width: 12, height: 16 }));
    assert_eq!(d2.counters.isp_record_failures, 0);
    assert_eq!(
        d2.pipeline_variants.created_in_frame, compiled_after_area_warmup,
        "переход на 1:1 при зуме не должен вызывать компиляцию новых ISP-пайплайнов"
    );
    let img2 = read_image(&bench);
    assert_uniform_color(
        &img2,
        reference_color(&bench.passport, scenes[2]),
        "ScreenSize zoom 2.0×",
    );

    // Обратный зум к 1.0× и последующий возврат к FullSensor.
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetCrop(ViewfinderCrop::FULL_SENSOR)),
        ViewfinderCommandOutcome::Applied
    );
    bench.show_next_frame();
    let d3 = bench.backend.diagnostics().viewfinder.expect("диагностика zoom 1.0×");
    assert_eq!(d3.output_extent, Some(ViewfinderExtent { width: 16, height: 21 }));
    assert_eq!(
        d3.pipeline_variants.created_in_frame, compiled_after_area_warmup,
        "возврат к AreaBox должен использовать уже прогретые варианты"
    );

    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetPreviewScale(ViewfinderPreviewScale::FullSensor)),
        ViewfinderCommandOutcome::Applied
    );
    bench.show_next_frame();
    let d4 = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("диагностика возврата FullSensor");
    assert_eq!(d4.preview_scale, ViewfinderPreviewScale::FullSensor);
    assert_eq!(d4.output_extent, Some(full_upright));
    assert_eq!(d4.counters.isp_record_failures, 0);

    let ctx = bench.backend.context().clone();
    bench.finish();
    assert_no_validation_errors(&ctx);
}

#[test]
fn screen_size_handles_16_9_and_1_1_aspect_switching() {
    use camera_contract::viewfinder_crop::CropAspect;

    let scenes = [neutral_gray(), reddish(), bluish(), neutral_gray()];
    let Some(mut bench) = ViewfinderBench::start_with_scenes(
        &config_with(ViewfinderMosaicPath::CleanedMosaic, ViewfinderPreviewScale::ScreenSize),
        &scenes,
    ) else {
        return;
    };
    bench.backend.resize(SMALL_SURFACE).expect("уменьшение surface");

    // 4:3 -> 16×21, 16:9 (32×18 сенсора -> 18×32 прямых ячеек) -> 16×28, 1:1 (24×24) -> 16×16.
    let cases = [
        (CropAspect::FOUR_BY_THREE, ViewfinderExtent { width: 16, height: 21 }),
        (CropAspect::SIXTEEN_BY_NINE, ViewfinderExtent { width: 16, height: 28 }),
        (CropAspect::SQUARE, ViewfinderExtent { width: 16, height: 16 }),
    ];
    for (step, (aspect, expected_extent)) in cases.into_iter().enumerate() {
        let crop = ViewfinderCrop::centered(aspect, ZoomFactor::NONE);
        let outcome = bench.backend.apply_viewfinder_command(ViewfinderCommand::SetCrop(crop));
        if step > 0 {
            assert_eq!(outcome, ViewfinderCommandOutcome::Applied, "aspect={aspect:?}");
        }
        bench.show_next_frame();
        let diag = bench.backend.diagnostics().viewfinder.expect("диагностика");
        assert_eq!(diag.output_extent, Some(expected_extent), "aspect={aspect:?}");
        assert_eq!(diag.counters.isp_record_failures, 0, "aspect={aspect:?}");
        let img = read_image(&bench);
        assert_eq!((img.width, img.height), (expected_extent.width, expected_extent.height));
        assert_uniform_color(
            &img,
            reference_color(&bench.passport, scenes[step]),
            &format!("{aspect:?}"),
        );
    }

    let ctx = bench.backend.context().clone();
    bench.finish();
    assert_no_validation_errors(&ctx);
}

#[test]
fn screen_size_delivers_awb_ae_and_color_scopes() {
    use std::collections::HashMap;
    use std::sync::Arc;

    use camera_contract::auto_exposure::ExposureProposalChannel;
    use camera_contract::geometry::{PixelRect, PixelSize};
    use camera_contract::three_a::DirectiveSlot;
    use gpu_vulkan::context::GpuContext;
    use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
    use gpu_vulkan::raw_mosaic_preview::MosaicSource;
    use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
    use raw_frame_stream::{RawFrameLease, RawFrameStream, RawFrameStreamConfig, ViewfinderPacing};
    use render_loop::ui_overlay::{UiOverlayCommand, UiOverlayOutcome};
    use render_loop::viewfinder::AutoExposureLinks;
    use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial};
    use support::{Journal, fake_surface};
    use viewfinder_rig::{Returned, bggr_sample, offer, present_until_processed, stream_passport, timing};
    use vulkan_support::{assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white};

    // 128×96 -> 48×64 прямых ячеек; на поверхности 36×48 AreaBox сжимает до 36×48 (48×36 ячеек >= 32×24 сетки AWB).
    const LARGE_FRAME: PixelSize = PixelSize::new(128, 96);
    const SCALED_SURFACE: SurfaceSize = SurfaceSize {
        width_px: 36,
        height_px: 48,
    };

    struct LargeImporter {
        context: GpuContext,
        cells: HashMap<i64, CellValues>,
        entries: HashMap<i64, (SyntheticRaw16, u64)>,
        counters: ImportCacheCounters,
    }

    impl CameraFrameImporter for LargeImporter {
        fn import_frame(
            &mut self,
            lease: &RawFrameLease,
            submission: SubmissionSerial,
        ) -> Result<MosaicSource, CameraImportError> {
            let sensor_ts = lease.passport().sensor_timestamp.as_nanos();
            if let Some((source, last_use)) = self.entries.get_mut(&sensor_ts) {
                *last_use = submission.0;
                self.counters.hits += 1;
                return Ok(source.source());
            }
            self.counters.misses += 1;
            let cell = *self
                .cells
                .get(&sensor_ts)
                .ok_or_else(|| CameraImportError::Platform(format!("неизвестный кадр {sensor_ts}")))?;
            let texels: Vec<u16> = (0..LARGE_FRAME.height)
                .flat_map(|y| (0..LARGE_FRAME.width).map(move |x| bggr_sample(cell, x, y)))
                .collect();
            let source = SyntheticRaw16::new(&self.context, LARGE_FRAME.width, LARGE_FRAME.height, &texels)?;
            let mosaic = source.source();
            self.entries.insert(sensor_ts, (source, submission.0));
            Ok(mosaic)
        }

        fn retire_completed(&mut self, completed: SubmissionSerial) {
            self.entries.retain(|_, (_, last_use)| *last_use > completed.0);
        }

        fn release_all_imports_gpu_idle(&mut self) {
            self.entries.clear();
        }

        fn imports_alive(&self) -> usize {
            self.entries.len()
        }

        fn cache_counters(&self) -> ImportCacheCounters {
            self.counters
        }
    }

    let mut cfg = config_with(ViewfinderMosaicPath::CleanedMosaic, ViewfinderPreviewScale::ScreenSize);
    cfg.viewfinder.auto_exposure.statistics_every_n_frames = 2;
    cfg.viewfinder.scopes = ScopesConfig {
        every_nth_frame: 1,
        model: small_model(),
        ..ScopesConfig::default()
    };
    let scenes = [neutral_gray(), reddish(), bluish(), neutral_gray(), reddish()];
    let ts_of = |i: usize| viewfinder_rig::GRAY_TS + 16_666_667 * i64::try_from(i).expect("кадр");
    let cells: HashMap<i64, CellValues> = scenes.iter().enumerate().map(|(i, s)| (ts_of(i), *s)).collect();

    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let white = held_white(viewfinder_rig::MANUAL_KELVIN);
    let _scope_labels = white.scope_labels.clone();
    let Some(backend) = headless_camera_backend_with_white_or_skip(
        &cfg,
        stream.viewfinder(),
        Box::new(move |context| {
            Ok(Box::new(LargeImporter {
                context: context.clone(),
                cells: cells.clone(),
                entries: HashMap::new(),
                counters: ImportCacheCounters::default(),
            }))
        }),
        white,
    ) else {
        return;
    };
    let mut backend = backend.with_auto_exposure(AutoExposureLinks {
        directives: DirectiveSlot::new(),
        proposals: ExposureProposalChannel::new(),
    });
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 1), SCALED_SURFACE)
        .expect("attach");
    assert_eq!(
        backend.apply_ui_overlay_command(UiOverlayCommand::Install(Box::new(IdleSource))),
        UiOverlayOutcome::Applied
    );

    let mut passport = stream_passport();
    passport.buffer_size = LARGE_FRAME;
    passport.valid_area = PixelRect {
        left: 0,
        top: 0,
        size: LARGE_FRAME,
    };
    passport.sensor_area = camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(LARGE_FRAME);
    let epoch = stream.producer().begin_stream(Arc::new(passport)).epoch;
    let returned = Arc::new(Returned::default());

    let mut frame_index = 0_u64;
    let mut shown_frames = 0_u64;
    let mut show = |backend: &mut render_loop::vulkan_backend::VulkanDisplayBackend| {
        let i = usize::try_from(shown_frames).expect("кадр");
        offer(&stream, epoch, ts_of(i), i64::try_from(i).expect("seq") + 1, &returned);
        shown_frames += 1;
        frame_index = present_until_processed(backend, frame_index, shown_frames);
    };

    show(&mut backend);
    backend.context().wait_idle().expect("wait_idle");

    let scope = scope_rig::request_with_scan(
        ScopeKind::Waveform,
        VectorscopeAxes::YCbCrBt709,
        ScopeScan::Upright,
        160,
        96,
    );
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::Scopes(ScopeIntent::Show(scope))),
        ViewfinderCommandOutcome::Applied
    );

    for step in 1..scenes.len() {
        show(&mut backend);
        backend.context().wait_idle().expect("wait_idle");
        let gpu_counters = backend
            .read_scope_counters()
            .expect("чтение счётчиков")
            .expect("счётчики приборов");
        let image = backend
            .read_viewfinder_image()
            .expect("чтение изображения")
            .expect("изображение есть");
        assert_eq!((image.width, image.height), (36, 48));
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
        assert_eq!(gpu_counters, expected, "шаг {step}: прибор на ScreenSize");
    }

    for _ in 0..FRAMES_TO_FLUSH_SLOTS {
        assert_presented_or_skipped(backend.render_and_present(timing(frame_index)));
        frame_index += 1;
    }
    backend.context().wait_idle().expect("wait_idle");

    let diag = backend.diagnostics().viewfinder.expect("диагностика");
    assert_eq!(diag.preview_scale, ViewfinderPreviewScale::ScreenSize);
    assert_eq!(diag.counters.isp_record_failures, 0);
    assert!(
        diag.counters.statistics_published >= 2,
        "статистика AWB/AE обязана публиковаться в ScreenSize: {:?}",
        diag.counters
    );
    let ae = diag.auto_exposure.expect("AE включён");
    assert!(ae.counters.proposals_published >= 1, "AE не получил статистику: {ae:?}");

    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some(), "окно возвращено");
    assert_eq!(stream.counters().leaked_leases, 0);
    assert_no_validation_errors(backend.context());
}
