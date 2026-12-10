//! RADV-тесты кадра QuickTake (решение владельца F1): превью остаётся кадром фото (`4:3` или `1:1`), а в файл
//! `16:9` идёт ровно центральное окно этого кадра — то самое, которое экран показывает рамкой.
//!
//! * Выход цепочки — кадр фото шириной файла (`3840×2160` из `4:3` — цепочка `3840×2880`), поэтому пиксели окна
//!   совпадают с пикселями файла один к одному.
//! * Окно, из которого кодер читает каждый кадр, сверяется с ЕДИНОЙ формулой `video_contract::file_window_in_photo_frame`
//!   (её же использует экран для маски), а не со второй рукописной формулой.
//! * Взвод с окном внутри кадра фото несовместим со стабилизацией, `Dual-Cam` и старой цепочкой: явный отказ.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    DualCamArm, DualCamRenderConfig, RecordBoundary, StabilizationRequest, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeTargetExtent,
    VideoStabilizationAttachConfig,
};
use video_contract::{
    PhotoFrameShape, StabilizationMode, VideoFps, VideoSourceFrame, chain_extent_for_source_frame,
    file_window_in_photo_frame,
};
use video_path_rig::{RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

/// Размер кадра файла: `16:9`, мал для скорости (проверяется геометрия, а не качество).
const FILE_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Сколько кадров камеры гоним через кодер.
const FRAMES: usize = 4;
/// Допуск сравнения долей окна (числа `f32` из разных формул).
const FRACTION_TOLERANCE: f32 = 1e-4;

fn bench_config() -> RenderLoopConfig {
    let white = WhiteBalanceConfig {
        max_hidden_frames: 0,
        ..WhiteBalanceConfig::default()
    };
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: white,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn quicktake_spec(source_frame: VideoSourceFrame) -> VideoArmSpec {
    VideoArmSpec {
        source_frame,
        ..arm_spec(
            FILE_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

/// Взводит `source_frame`, гонит кадры и возвращает окна кодера, выход цепочки и число записанных кадров.
fn windows_of_encoder(
    source_frame: VideoSourceFrame,
) -> Option<(Vec<gpu_vulkan::source_window::SourceWindow>, (u32, u32))> {
    let mut bench = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES)?;
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), FILE_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        quicktake_spec(source_frame),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    for index in 0..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(index as u64));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    // Дописываем шаги: тики показа без новых кадров.
    for tail in 0..4 {
        bench.backend.render_with_video_steps(timing((FRAMES + tail) as u64));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let output = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .video_probe
        .video_output_extent
        .expect("цепочка взведена");
    let windows: Vec<_> = log
        .lock()
        .expect("log")
        .composed_windows
        .iter()
        .map(|(window, _blur)| *window)
        .collect();
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
    Some((windows, (output.width, output.height)))
}

#[test]
fn encoder_reads_exactly_the_window_the_screen_shows_for_each_photo_frame_shape() {
    for shape in [PhotoFrameShape::FourByThree, PhotoFrameShape::Square] {
        let source_frame = VideoSourceFrame::PhotoFrame(shape);
        let Some((windows, output_extent)) = windows_of_encoder(source_frame) else {
            return;
        };

        // Выход цепочки — кадр фото шириной файла.
        let expected_chain =
            chain_extent_for_source_frame(FILE_EXTENT.width, FILE_EXTENT.height, source_frame).expect("альбомный файл");
        assert_eq!(
            output_extent, expected_chain,
            "{shape:?}: выход цепочки = кадр фото шириной файла"
        );
        assert_eq!(windows.len(), FRAMES, "{shape:?}: все кадры камеры дошли до кодера");

        let expected = file_window_in_photo_frame(shape);
        for window in &windows {
            let mapping = window.mapping();
            // Окно лежит на изображении цепочки: его содержимое — весь выход цепочки.
            assert_eq!(
                (mapping.content[0] as u32, mapping.content[1] as u32),
                expected_chain,
                "{shape:?}: содержимое окна — выход цепочки"
            );
            // По длинной оси (ширина альбомного кадра цепочки) — весь кадр.
            assert!(mapping.origin[0].abs() < 1e-3, "{shape:?}: {mapping:?}");
            assert!(
                (mapping.step[0] - mapping.content[0]).abs() < 1e-3,
                "{shape:?}: {mapping:?}"
            );
            // По короткой оси — ровно окно из общей формулы (то же, что рисует маска на экране).
            let length = mapping.step[1] / mapping.content[1];
            let start = mapping.origin[1] / mapping.content[1];
            assert!(
                (length - expected.length).abs() < FRACTION_TOLERANCE,
                "{shape:?}: длина окна {length} ≠ формула {}",
                expected.length
            );
            assert!(
                (start - expected.start).abs() < FRACTION_TOLERANCE,
                "{shape:?}: начало окна {start} ≠ формула {}",
                expected.start
            );
            // Окно — ровно кадр файла: пропорции `16:9`, без растяжения.
            let aspect = mapping.step[0] / mapping.step[1];
            let file_aspect = FILE_EXTENT.width as f32 / FILE_EXTENT.height as f32;
            assert!(
                (aspect - file_aspect).abs() < 1e-2,
                "{shape:?}: окно {aspect} ≠ файл {file_aspect}"
            );
        }
    }
}

#[test]
fn file_frame_source_reads_the_whole_chain_image_without_a_window() {
    let Some((windows, output_extent)) = windows_of_encoder(VideoSourceFrame::MatchesFile) else {
        return;
    };
    assert_eq!(
        output_extent,
        (FILE_EXTENT.width, FILE_EXTENT.height),
        "режим VIDEO: выход цепочки = кадр файла"
    );
    assert_eq!(windows.len(), FRAMES);
    for window in &windows {
        let mapping = window.mapping();
        assert_eq!(
            mapping.step, mapping.content,
            "кадр файла читается целиком: {mapping:?}"
        );
        assert_eq!(mapping.origin, [0.0, 0.0]);
    }
}

#[test]
fn photo_frame_window_is_refused_with_stabilization_dual_cam_or_the_legacy_chain() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 1) else {
        return;
    };
    let photo = VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree);
    let refused = |outcome: VideoProbeCommandOutcome| matches!(outcome, VideoProbeCommandOutcome::Rejected { .. });

    let stabilized = VideoArmSpec {
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: StabilizationMode::Standard,
            ..Default::default()
        }),
        ..quicktake_spec(photo)
    };
    assert!(
        refused(
            bench
                .backend
                .apply_video_probe_command(VideoProbeCommand::Arm(stabilized))
        ),
        "стабилизация считает кадр цепочки кадром файла"
    );
    let dual_cam = VideoArmSpec {
        dual_cam: DualCamArm::RearPlusFront(DualCamRenderConfig::default()),
        ..quicktake_spec(photo)
    };
    assert!(
        refused(
            bench
                .backend
                .apply_video_probe_command(VideoProbeCommand::Arm(dual_cam))
        ),
        "композиция Dual-Cam считает кадр цепочки кадром файла"
    );
    let legacy = VideoArmSpec {
        chain_mode: VideoProbeChainMode::LegacyViewfinderUpscale,
        ..quicktake_spec(photo)
    };
    assert!(
        refused(bench.backend.apply_video_probe_command(VideoProbeCommand::Arm(legacy))),
        "окно внутри кадра фото возможно только на единой цепочке"
    );
    let portrait_file = VideoArmSpec {
        target_extent: VideoProbeTargetExtent { width: 72, height: 128 },
        ..quicktake_spec(photo)
    };
    assert!(
        refused(
            bench
                .backend
                .apply_video_probe_command(VideoProbeCommand::Arm(portrait_file))
        ),
        "окно по короткой оси для неальбомного файла не построить"
    );
    // Ни один из отказов не оставил взведённый путь.
    assert!(!bench.backend.diagnostics().viewfinder.expect("vf").video_probe.active);
    bench.finish();
}
