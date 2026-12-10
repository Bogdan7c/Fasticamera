//! `Dual-Cam` при прямой записи (пакет P2c, п. 2): основной ISP пишет кадр задней камеры прямо в картинку кодера, а
//! карточка фронталки (скругление, рамка, тень) рисуется поверх него растровым проходом без копии основного кадра.
//!
//! Проверяются результаты шагов, а не вызовы:
//! * каждый кадр файла идёт прямым маршрутом (`routes.direct == кадров`), проходов переноса с PiP нет, а карточка с
//!   кадром фронталки и той же геометрией, что на пути с переносом, записана поверх КАЖДОГО кадра;
//! * метки файла — метки задней, соседние кадры берут разные кадры фронталки;
//! * ведущие кадры фронталки на простое задней читают картинку «для показа» (при половинном превью полного кадра у
//!   шага нет — раньше первый такой кадр терялся как «источник недоступен»);
//! * свап слоёв (фронталка на фоне) остаётся на пути с переносом с отдельной причиной, и ни один кадр не теряется,
//!   в том числе при свапе туда и обратно посреди записи (граница «полный кадр / картинка для показа»).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod dual_cam_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};

use camera_contract::geometry::SensorOrientation;
use dual_cam_rig::pair_stand::{DualRig, RECORDED_FRAMES, rear_plus_front, spec_30};
use dual_cam_rig::{DualCamHeadlessSink, DualCamSinkLog};
use lens_flip_rig::{BACK_SIZE, ENCODER_EXTENT, passport_for, render_config};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{PreviewScalePolicy, RenderLoopConfig, VideoPathAbConfig};
use render_loop::path_timing::{AppliedPreviewScale, ThroughChainReason};
use render_loop::viewfinder::{DualCamArm, DualCamRenderConfig, ViewfinderCommand, ViewfinderCommandOutcome};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VideoProbeSinkBackend as _};
use video_contract::{DualCamWindowSource, PipGeometry};
use video_path_rig::{START_AT_ANY_FRAME, arm_and_attach_sink, stop_and_disarm};

/// Конфигурация стенда с половинным превью прямых шагов (то, что телефон выбирает для экрана).
fn half_preview_config() -> RenderLoopConfig {
    let base = render_config();
    RenderLoopConfig {
        video_path_ab: VideoPathAbConfig {
            preview_scale: PreviewScalePolicy::AlwaysHalf,
            ..base.video_path_ab.clone()
        },
        ..base
    }
}

/// Подставной кодер этого стенда: прямая запись включена или нет.
fn sink_for(rig: &DualRig, log: &Arc<Mutex<DualCamSinkLog>>, direct: bool) -> DualCamHeadlessSink {
    let sink = DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(log),
    );
    if direct { sink.with_direct_write() } else { sink }
}

fn pip_with_window(window_source: DualCamWindowSource) -> DualCamArm {
    DualCamArm::RearPlusFront(DualCamRenderConfig {
        enabled: false,
        pip: PipGeometry {
            window_source,
            ..PipGeometry::default()
        },
        mirror_front_in_output: false,
    })
}

#[test]
fn dual_cam_frames_are_written_directly_with_the_front_card_drawn_over_every_one_of_them() {
    // Эталон: тот же ролик по пути с переносом (приёмник без прямой записи) — геометрия и источник карточки.
    let reference_cards = {
        let Some(mut rig) = DualRig::new() else { return };
        let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
        let sink = sink_for(&rig, &log, false);
        arm_and_attach_sink(
            &mut rig.backend,
            spec_30(rear_plus_front()),
            Box::new(sink),
            START_AT_ANY_FRAME,
        );
        for _ in 0..RECORDED_FRAMES {
            rig.tick_both_cameras();
        }
        let routes = rig.backend.diagnostics().video_path_timing.encoder_routes;
        assert_eq!(routes.direct, 0, "эталон идёт переносом: {routes:?}");
        stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
        rig.finish();
        let log = log.lock().expect("log");
        assert_eq!(log.frames.len(), RECORDED_FRAMES, "эталон: карточка на каждом кадре");
        log.frames
            .iter()
            .map(|frame| (frame.pip_card, frame.pip.window))
            .collect::<Vec<_>>()
    };

    let Some(mut rig) = DualRig::new() else { return };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = sink_for(&rig, &log, true);
    if !sink.supports_direct_write() {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    arm_and_attach_sink(
        &mut rig.backend,
        spec_30(rear_plus_front()),
        Box::new(sink),
        START_AT_ANY_FRAME,
    );
    let rear_timestamps: Vec<i64> = (0..RECORDED_FRAMES).map(|_| rig.tick_both_cameras()).collect();

    let diagnostics = rig.backend.diagnostics();
    let routes = diagnostics.video_path_timing.encoder_routes;
    assert_eq!(
        routes.direct, RECORDED_FRAMES as u64,
        "каждый кадр файла — прямой записью: {routes:?}"
    );
    assert_eq!(routes.through_chain_total(), 0, "{routes:?}");
    let dual = diagnostics.camera.expect("camera").dual_cam;
    assert_eq!(dual.pairing.pairs, RECORDED_FRAMES as u64, "{:?}", dual.pairing);
    assert_eq!(
        dual.pip_frames_composed_encoder, RECORDED_FRAMES as u64,
        "кадры с карточкой учтены"
    );
    {
        let log = log.lock().expect("log");
        assert_eq!(
            log.presented_pts_ns, rear_timestamps,
            "метки файла — метки кадров задней"
        );
        assert!(
            log.frames.is_empty(),
            "двухслойной композиции с переносом основного кадра нет: {}",
            log.frames.len()
        );
        assert_eq!(log.direct_cards.len(), RECORDED_FRAMES, "карточка поверх каждого кадра");
        let drawn: Vec<_> = log
            .direct_cards
            .iter()
            .map(|(_, card)| (card.pip_card, card.pip.window))
            .collect();
        assert_eq!(
            drawn, reference_cards,
            "карточка и её источник те же, что у двухслойной композиции с переносом"
        );
        let card_timestamps: Vec<i64> = log.direct_cards.iter().map(|(pts, _)| *pts).collect();
        assert_eq!(
            card_timestamps, rear_timestamps,
            "карточка стоит на кадре со своей меткой"
        );
        for (index, pair) in log.direct_cards.windows(2).enumerate() {
            assert_ne!(
                pair[0].1.pip.image.view,
                pair[1].1.pip.image.view,
                "кадры {index} и {}: повтор кадра фронталки",
                index + 1
            );
        }
    }
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn lead_frames_of_the_front_camera_are_written_with_the_half_preview_where_no_full_frame_exists() {
    let Some(mut rig) = DualRig::with_config(half_preview_config()) else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = sink_for(&rig, &log, true);
    if !sink.supports_direct_write() {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    arm_and_attach_sink(
        &mut rig.backend,
        spec_30(rear_plus_front()),
        Box::new(sink),
        START_AT_ANY_FRAME,
    );
    for _ in 0..4 {
        rig.tick_both_cameras();
    }
    // Холодная смена объектива: поток задней ушёл на 8 периодов, фронталка жива и ведёт файл.
    rig.primary.producer().end_stream(rig.primary_epoch);
    const STALL_PERIODS: usize = 8;
    let front_only: Vec<i64> = (0..STALL_PERIODS).map(|_| rig.tick_front_only()).collect();
    let ultra_wide = Arc::new(passport_for("3", BACK_SIZE, SensorOrientation::Degrees90));
    rig.primary_epoch = rig.primary.producer().begin_stream(ultra_wide).epoch;
    for _ in 0..4 {
        rig.tick_both_cameras();
    }
    let diagnostics = rig.backend.diagnostics();
    assert_eq!(
        diagnostics.video_path_timing.applied_preview,
        AppliedPreviewScale::Half,
        "стенд проверяет именно половинное превью"
    );
    let probe = diagnostics.viewfinder.expect("viewfinder").video_probe;
    assert_eq!(
        probe.source_unavailable_frames, 0,
        "ведущему кадру хватает картинки «для показа», полный кадр не нужен: {probe:?}"
    );
    let log = log.lock().expect("log");
    let led: Vec<i64> = log
        .presented_pts_ns
        .iter()
        .copied()
        .filter(|pts| front_only.contains(pts))
        .collect();
    assert!(
        led.len() >= STALL_PERIODS - 1,
        "ведущих кадров {} из {STALL_PERIODS}",
        led.len()
    );
    // Ведущие кадры — через двухслойную композицию поверх размытой задней, прочитанной из картинки «для показа».
    let led_frames: Vec<_> = log.frames.iter().filter(|frame| frame.base_blur_px > 0.0).collect();
    assert!(!led_frames.is_empty(), "размытая основа ведущих кадров записана");
    for frame in &led_frames {
        assert_eq!(
            (frame.base.image.extent.width, frame.base.image.extent.height),
            (ENCODER_EXTENT.width / 2, ENCODER_EXTENT.height / 2),
            "основа ведущего кадра — половинная картинка для показа"
        );
    }
    drop(log);
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn a_layer_swap_keeps_the_copy_route_with_its_own_reason_and_loses_no_frame_with_the_half_preview() {
    let Some(mut rig) = DualRig::with_config(half_preview_config()) else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = sink_for(&rig, &log, true);
    if !sink.supports_direct_write() {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    arm_and_attach_sink(
        &mut rig.backend,
        spec_30(pip_with_window(DualCamWindowSource::RearInPip)),
        Box::new(sink),
        START_AT_ANY_FRAME,
    );
    let rear_timestamps: Vec<i64> = (0..RECORDED_FRAMES).map(|_| rig.tick_both_cameras()).collect();
    let diagnostics = rig.backend.diagnostics();
    let routes = diagnostics.video_path_timing.encoder_routes;
    assert_eq!(
        routes.direct, 0,
        "фронталка на фоне растягивается на файл: прямой записи нет: {routes:?}"
    );
    assert_eq!(
        routes.through_chain_for(ThroughChainReason::FrontCameraIsBaseLayer),
        RECORDED_FRAMES as u64,
        "{routes:?}"
    );
    let probe = diagnostics.viewfinder.expect("viewfinder").video_probe;
    assert_eq!(
        probe.source_unavailable_frames, 0,
        "задняя в карточке читается с картинки «для показа»: {probe:?}"
    );
    let log = log.lock().expect("log");
    assert_eq!(log.presented_pts_ns, rear_timestamps, "ни один кадр файла не потерян");
    assert_eq!(
        log.frames.len(),
        RECORDED_FRAMES,
        "каждый кадр — двухслойная композиция"
    );
    assert!(log.direct_cards.is_empty());
    drop(log);
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn a_failed_card_over_a_direct_write_fails_the_encoder_visibly_and_presents_no_half_drawn_frame() {
    let Some(mut rig) = DualRig::new() else { return };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = sink_for(&rig, &log, true).with_failing_card();
    if !sink.supports_direct_write() {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    arm_and_attach_sink(
        &mut rig.backend,
        spec_30(rear_plus_front()),
        Box::new(sink),
        START_AT_ANY_FRAME,
    );
    for _ in 0..6 {
        rig.tick_both_cameras();
    }
    let probe = rig.backend.diagnostics().viewfinder.expect("viewfinder").video_probe;
    assert!(
        probe.failed,
        "сбой карточки не молчит: кодер помечен сбойным: {probe:?}"
    );
    assert!(
        probe.drops_encoder_error >= 1,
        "потеря кадра учтена как ошибка кодера: {probe:?}"
    );
    assert!(
        log.lock().expect("log").presented_pts_ns.is_empty(),
        "кадр без карточки в файл не уходит: показ сбойного кодера отброшен"
    );
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn swapping_the_layers_back_and_forth_mid_recording_keeps_every_frame_under_both_preview_sizes() {
    for (label, config) in [
        ("половинное превью", half_preview_config()),
        ("полное превью", render_config()),
    ] {
        let Some(mut rig) = DualRig::with_config(config) else {
            return;
        };
        let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
        let sink = sink_for(&rig, &log, true);
        if !sink.supports_direct_write() {
            eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
            return;
        }
        arm_and_attach_sink(
            &mut rig.backend,
            spec_30(rear_plus_front()),
            Box::new(sink),
            START_AT_ANY_FRAME,
        );
        const SEGMENT_FRAMES: usize = 6;
        let mut timestamps: Vec<i64> = (0..SEGMENT_FRAMES).map(|_| rig.tick_both_cameras()).collect();
        for window_source in [DualCamWindowSource::RearInPip, DualCamWindowSource::FrontInPip] {
            let swapped = DualCamRenderConfig {
                enabled: true,
                pip: PipGeometry {
                    window_source,
                    ..PipGeometry::default()
                },
                mirror_front_in_output: false,
            };
            assert_eq!(
                rig.backend
                    .apply_viewfinder_command(ViewfinderCommand::SetDualCam(swapped)),
                ViewfinderCommandOutcome::Applied
            );
            timestamps.extend((0..SEGMENT_FRAMES).map(|_| rig.tick_both_cameras()));
        }
        let diagnostics = rig.backend.diagnostics();
        let routes = diagnostics.video_path_timing.encoder_routes;
        // Фронталка на фоне — только средний отрезок; до и после задняя пишется прямо.
        assert_eq!(
            routes.through_chain_for(ThroughChainReason::FrontCameraIsBaseLayer),
            SEGMENT_FRAMES as u64,
            "{label}: {routes:?}"
        );
        assert_eq!(routes.direct, (2 * SEGMENT_FRAMES) as u64, "{label}: {routes:?}");
        let probe = diagnostics.viewfinder.expect("viewfinder").video_probe;
        assert_eq!(probe.source_unavailable_frames, 0, "{label}: {probe:?}");
        assert_eq!(
            log.lock().expect("log").presented_pts_ns,
            timestamps,
            "{label}: ни один кадр не потерян"
        );
        let log = log.lock().expect("log");
        assert_eq!(
            log.direct_cards.len(),
            2 * SEGMENT_FRAMES,
            "{label}: карточка на каждом прямом кадре"
        );
        assert_eq!(
            log.frames.len(),
            SEGMENT_FRAMES,
            "{label}: двухслойная композиция на кадрах свапа"
        );
        drop(log);
        stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
        rig.finish();
    }
}
