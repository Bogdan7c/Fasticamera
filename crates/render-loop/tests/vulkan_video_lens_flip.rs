//! Сквозные GPU-тесты зума (`0.6×..4×`), сохранения `FusedDenoiser` и переворота `back ↔ front`
//! внутри единого видеопотока `UnifiedVideoIsp` поверх настоящего `VulkanDisplayBackend` (RADV):
//! * цифровой зум (`1× → 2× → 4×`) при `StabilizationMode::Off` и `Standard` меняет кадрирование
//!   выхода кодера без перевыделения `FusedDenoiser`, без чёрных кадров и при постоянном `target_extent`;
//! * переворот `back (90°, 160×120) → StreamInactive → front (270°, 96×72 @ 30 fps) → back (90°)`:
//!   - в холодной паузе (`StreamInactive`) шлёт удержанный кадр с мягким нарастающим размытием (`A2`);
//!   - на фронтальной камере задаёт относительный поворот `Rotate180` без зеркалирования в файл (`VD16`);
//!   - при `30 fps` на фронте внутри записи `60 fps` пишет каждый кадр дважды (шаг ровно в период файла) без
//!     второго прогона через `FusedDenoiser` (D1, `front_doubled_frames`);
//!   - возвращает `SourceRotation::Identity` при обратном перевороте на заднюю камеру;
//!   - сохраняет строгую монотонность PTS, `VVL = 0/0` и `leaked_leases = 0`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};

use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::CropAspect;
use camera_contract::zoom::{ZoomFraming, ZoomRatio};
use gpu_vulkan::source_window::{HorizontalMirror, SourceRotation};
use lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, InspectLog, InspectingHeadlessSink,
    corner_red_minus_blue, lens_catalog, mean_luma, offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoProbeCommandOutcome, VideoStabilizationAttachConfig, ViewfinderCommand,
    ViewfinderCommandOutcome, ViewfinderFraming,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VulkanDisplayBackend};
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_contract::{HorizonBehavior, StabilizationMode};
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_and_attach_sink, arm_spec, attach_encoder_command, stop_and_disarm};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

#[test]
fn video_digital_zoom_scales_center_without_black_frames_or_denoiser_reallocation() {
    for with_stab in [false, true] {
        let cfg = render_config();
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_look_ahead_frames: if with_stab { 4 } else { 0 },
            ..RawFrameStreamConfig::default()
        });
        let motion = denoise_rig::FakeMotionSource::new(true);
        let white = held_white(MANUAL_KELVIN);
        let Some(mut backend) = headless_camera_backend_with_white_or_skip(
            &cfg,
            stream.viewfinder(),
            Box::new(|ctx| Ok(Box::new(BullseyeImporter::new(ctx.clone())))),
            white,
        ) else {
            return;
        };
        backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));

        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
            .expect("surface");
        let catalog = lens_catalog();
        let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
        let epoch = stream.producer().begin_stream(passport).epoch;
        let ret = Arc::new(Returned::default());

        let log = Arc::new(Mutex::new(InspectLog::default()));
        if with_stab {
            let spec = VideoArmSpec {
                stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
                stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
                    mode: StabilizationMode::Standard,
                    look_ahead_frames: 3,
                    horizon_behavior: HorizonBehavior::Disabled,
                    ois_mode: OisCompensationMode::PureGyro,
                    horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
                    ..Default::default()
                }),
                ..unified_60()
            };
            arm(&mut backend, spec);
            assert_eq!(
                attach_encoder_command(&mut backend, &journal, 11, &spec, START_AT_ANY_FRAME),
                VideoProbeCommandOutcome::Applied
            );
        } else {
            let sink = Box::new(InspectingHeadlessSink::new(
                backend.context(),
                VIDEO_ENCODER_LANES,
                ENCODER_EXTENT,
                Arc::clone(&log),
            ));
            arm_and_attach_sink(&mut backend, unified_60(), sink, START_AT_ANY_FRAME);
        }

        let mut fi = 0_u64;
        let mut seq = 1_i64;
        let mut now_ns = GRAY_TS;
        let step_zoom = |backend: &mut VulkanDisplayBackend,
                         fi: &mut u64,
                         seq: &mut i64,
                         now_ns: &mut i64,
                         ratio: f32,
                         count: usize| {
            let cmd = ViewfinderCommand::SetFraming(ViewfinderFraming {
                crop: FramingCrop::Zoom(ZoomFraming {
                    aspect: CropAspect::LongToShort { long: 16, short: 9 },
                    facing: LensFacing::Back,
                    ratio: ZoomRatio::new(ratio).expect("ratio"),
                    catalog: Arc::clone(&catalog),
                }),
                destination: FramingDestination::Configured,
            });
            assert_eq!(backend.apply_viewfinder_command(cmd), ViewfinderCommandOutcome::Applied);
            for _ in 0..count {
                *now_ns += 16_666_667;
                motion.push_zero_gyro_up_to(*now_ns);
                offer_with_noise(&stream, epoch, *now_ns, *seq, &ret);
                *seq += 1;
                assert_presented_or_skipped(
                    backend.render_with_video_steps_at_presentation_time(timing_at(*fi, *now_ns)),
                );
                *fi += 1;
            }
        };

        step_zoom(&mut backend, &mut fi, &mut seq, &mut now_ns, 1.0, 5);
        let vf_diag = backend.diagnostics().viewfinder.expect("vf");
        let restarts_after_1x = vf_diag.denoise.frames_restarted;
        let out_1x = backend
            .read_video_output_image()
            .expect("read")
            .unwrap_or_else(|| panic!("1x img missing! diag={vf_diag:?}"));
        assert_eq!(
            (out_1x.width, out_1x.height),
            (ENCODER_EXTENT.width, ENCODER_EXTENT.height)
        );
        assert!(mean_luma(&out_1x.pixels) > 0.01, "1× кадр не должен быть чёрным");
        let corner_1x = corner_red_minus_blue(&out_1x.pixels, out_1x.width);

        step_zoom(&mut backend, &mut fi, &mut seq, &mut now_ns, 2.0, 3);
        let out_2x = backend.read_video_output_image().expect("read").expect("2x img");
        assert!(mean_luma(&out_2x.pixels) > 0.01, "2× кадр не должен быть чёрным");

        step_zoom(&mut backend, &mut fi, &mut seq, &mut now_ns, 4.0, 4);
        let out_4x = backend.read_video_output_image().expect("read").expect("4x img");
        assert_eq!(
            (out_4x.width, out_4x.height),
            (ENCODER_EXTENT.width, ENCODER_EXTENT.height)
        );
        let corner_4x = corner_red_minus_blue(&out_4x.pixels, out_4x.width);
        assert!(
            corner_4x > corner_1x + 0.1,
            "при 4× зуме угол кадра должен сместиться из тёмно-синего кольца в красный центр: 1x={corner_1x:.3}, 4x={corner_4x:.3}"
        );

        let diag = backend.diagnostics();
        let vf = diag.viewfinder.expect("vf");
        assert!(
            vf.denoise.frames_folded >= 4,
            "шумодав должен активно складывать кадры (stab={with_stab}): {:?}",
            vf.denoise
        );
        assert_eq!(
            vf.denoise.frames_restarted, restarts_after_1x,
            "цифровой зум не должен сбрасывать/перевыделять FusedDenoiser (stab={with_stab}): {:?}",
            vf.denoise
        );
        assert!(vf.denoise.last_reset_cause.is_none());
        assert!(vf.video_probe.frames_composed > 0);
        assert_eq!(vf.video_probe.drops_encoder_error, 0);

        stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
        stream.producer().end_stream(epoch);
        assert!(backend.detach().is_some());
        let counters = stream.counters();
        assert_eq!(counters.leaked_leases, 0, "{counters:?}");
        assert_no_validation_errors(backend.context());
    }
}

#[test]
fn video_back_to_front_flip_holds_blurred_transition_rotates_180_and_doubles_front() {
    let cfg = render_config();
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let white = held_white(MANUAL_KELVIN);
    let Some(mut backend) = headless_camera_backend_with_white_or_skip(
        &cfg,
        stream.viewfinder(),
        Box::new(|ctx| Ok(Box::new(BullseyeImporter::new(ctx.clone())))),
        white,
    ) else {
        return;
    };
    // Окно заполнителя переворота длится секунды синтетического времени: шаги видео идут по `expected_present`
    // стенда (`render_with_video_steps_at_presentation_time`).
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 20), DISPLAY_SIZE)
        .expect("surface");

    let catalog = lens_catalog();
    let back_passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let mut epoch = stream.producer().begin_stream(back_passport).epoch;
    let ret = Arc::new(Returned::default());

    let log = Arc::new(Mutex::new(InspectLog::default()));
    let sink = Box::new(InspectingHeadlessSink::new(
        backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut backend, unified_60(), sink, START_AT_ANY_FRAME);

    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Zoom(ZoomFraming {
                aspect: CropAspect::LongToShort { long: 16, short: 9 },
                facing: LensFacing::Back,
                ratio: ZoomRatio::ONE,
                catalog: Arc::clone(&catalog),
            }),
            destination: FramingDestination::Configured,
        })),
        ViewfinderCommandOutcome::Applied
    );

    let mut fi = 0_u64;
    let mut seq = 1_i64;
    let mut now_ns = GRAY_TS;

    // 1. Живые кадры задней камеры (60 fps).
    for _ in 0..4 {
        now_ns += 16_666_667;
        offer_with_noise(&stream, epoch, now_ns - 20_000_000, seq, &ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(fi, now_ns)));
        viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
        fi += 1;
    }
    viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
    let back_frames_len = log.lock().expect("log").composed.len();
    assert!(
        back_frames_len >= 4,
        "back_frames_len={back_frames_len}, vf={:?}",
        backend.diagnostics().viewfinder
    );
    assert!(
        log.lock()
            .expect("log")
            .composed
            .iter()
            .all(|f| f.rotation == SourceRotation::Identity
                && f.blur_radius_px == 0.0
                && f.mirror == HorizontalMirror::Off),
        "на задней стартовой камере поворот Identity и размытие 0"
    );

    // 2. Закрытие задней камеры (`StreamInactive` на ~250 мс): кодер получает размытые удержанные кадры.
    stream.producer().end_stream(epoch);
    for _ in 0..15 {
        now_ns += 16_666_667;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(fi, now_ns)));
        viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
        fi += 1;
    }
    let diag_gap = backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert!(
        diag_gap.held_transition_frames > 0,
        "в паузе back->front обязаны синтезироваться размытые удержанные кадры: {diag_gap:?}"
    );
    let transition_blurs: Vec<f32> = log.lock().expect("log").composed[back_frames_len..]
        .iter()
        .map(|f| f.blur_radius_px)
        .collect();
    assert!(
        transition_blurs.iter().any(|&b| b > 1.0),
        "во время StreamInactive радиус размытия должен нарастать: {transition_blurs:?}"
    );

    // 3. Открытие фронтальной камеры (`"1"`, 270°, меньший сенсор 96×72, 30 fps внутри 60 fps ролика).
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Zoom(ZoomFraming {
                aspect: CropAspect::LongToShort { long: 16, short: 9 },
                facing: LensFacing::Front,
                ratio: ZoomRatio::ONE,
                catalog: Arc::clone(&catalog),
            }),
            destination: FramingDestination::Configured,
        })),
        ViewfinderCommandOutcome::Applied
    );
    let front_passport = Arc::new(passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270));
    epoch = stream.producer().begin_stream(front_passport).epoch;

    let front_start_idx = log.lock().expect("log").composed.len();
    for pair in 0..4 {
        // Первый тик с новым кадром фронта (раз в 33.33 мс) -> прогон через Denoiser + Rotate180.
        now_ns += 16_666_667;
        offer_with_noise(&stream, epoch, now_ns - 25_000_000, seq, &ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(fi, now_ns)));
        viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
        fi += 1;

        // Запоминаем число записанных проходов ISP сразу после живого кадра (счёт — при сабмите шага).
        let unified_before = backend.diagnostics().viewfinder.expect("vf").counters.frames_processed;

        // Второй тик через 16.67 мс без нового кадра фронта (`30 fps`): дубль уже записан шагом кадра, ISP не идёт.
        now_ns += 16_666_667;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(fi, now_ns)));
        viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
        fi += 1;

        let unified_after = backend.diagnostics().viewfinder.expect("vf").counters.frames_processed;
        assert_eq!(
            unified_after, unified_before,
            "тик без кадра фронта на паре {pair} не гоняет FusedDenoiser и VideoFastIsp"
        );
    }
    let diag_front = backend.diagnostics().viewfinder.expect("vf").video_probe;
    // Дубль кадра фронтальной камеры пишется, когда известна метка СЛЕДУЮЩЕГО живого кадра (FixB2 #11: дубль не должен
    // столкнуться со следующим кадром, если HAL выдал пачку). Поэтому из 4 кадров дублированы 3, дубль четвёртого ждёт
    // следующего кадра; его слот при уходе фронтальной камеры закроет заполнитель, дыры в файле нет.
    assert_eq!(
        diag_front.front_doubled_frames, 3,
        "каждый кадр фронтальной 30 fps, за которым пришёл следующий, записан дважды в ролик 60 fps: {diag_front:?}"
    );
    // До первого кадра фронта заполнитель ещё может дописать размытый слот паузы: живые кадры — без размытия.
    let front_frames: Vec<_> = log.lock().expect("log").composed[front_start_idx..]
        .iter()
        .filter(|frame| frame.blur_radius_px == 0.0)
        .cloned()
        .collect();
    assert_eq!(
        front_frames.len(),
        7,
        "4 кадра фронта + 3 дубля (дубль четвёртого ждёт следующего кадра)"
    );
    assert!(
        front_frames.iter().all(|f| f.rotation == SourceRotation::Rotate180
            && f.blur_radius_px == 0.0
            && f.mirror == HorizontalMirror::Off),
        "фронтальная 270° при старте с 90° обязана идти в кодер с Rotate180 без зеркала: {front_frames:?}"
    );

    let front_end_idx = log.lock().expect("log").composed.len();

    // 4. Обратный переворот на заднюю камеру (`Degrees90`).
    stream.producer().end_stream(epoch);
    now_ns += 16_666_667;
    assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(fi, now_ns)));
    viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
    fi += 1;

    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetFraming(ViewfinderFraming {
            crop: FramingCrop::Zoom(ZoomFraming {
                aspect: CropAspect::LongToShort { long: 16, short: 9 },
                facing: LensFacing::Back,
                ratio: ZoomRatio::ONE,
                catalog,
            }),
            destination: FramingDestination::Configured,
        })),
        ViewfinderCommandOutcome::Applied
    );
    let back_again = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    epoch = stream.producer().begin_stream(back_again).epoch;
    let return_start_idx = log.lock().expect("log").composed.len();
    for _ in 0..3 {
        now_ns += 16_666_667;
        offer_with_noise(&stream, epoch, now_ns - 20_000_000, seq, &ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_with_video_steps_at_presentation_time(timing_at(fi, now_ns)));
        viewfinder_rig::flush_encoder_presents(&mut backend, now_ns);
        fi += 1;
    }
    // Заполнитель теперь дописывает слоты до метки первого кадра задней без дыры: это размытые удержанные кадры
    // (Rotate180 от фронтальной), живые кадры — без размытия.
    let return_frames: Vec<_> = log.lock().expect("log").composed[return_start_idx..]
        .iter()
        .filter(|frame| frame.blur_radius_px == 0.0)
        .cloned()
        .collect();
    assert!(
        !return_frames.is_empty(),
        "после возврата на заднюю в кодер пошли живые кадры"
    );
    assert!(
        return_frames
            .iter()
            .all(|f| f.rotation == SourceRotation::Identity && f.blur_radius_px == 0.0),
        "после возврата на заднюю поворот кодера снова Identity: {return_frames:?}"
    );

    // Проверяем строгую монотонность PTS за весь составной ролик.
    let presented = log.lock().expect("log").presented.clone();
    assert!(
        presented.len() >= 20,
        "ожидали полный поток кадров, получено {}",
        presented.len()
    );
    assert!(
        presented.windows(2).all(|w| w[1].0 == w[0].0 + 1 && w[1].1 > w[0].1),
        "таймштампы кодера обязаны быть строго монотонными через оба переворота: {presented:?}"
    );

    // Метки дублей фронта: шаг ровно в период файла 60 fps (16 666 666 нс) после основного кадра.
    let front_pts: Vec<i64> = {
        let log = log.lock().expect("log");
        log.composed[front_start_idx..front_end_idx]
            .iter()
            .zip(&log.presented[front_start_idx..front_end_idx])
            .filter(|(frame, _)| frame.blur_radius_px == 0.0)
            .map(|(_, &(_, pts))| pts)
            .collect()
    };
    assert_eq!(front_pts.len(), 7);
    for pair in front_pts[..6].chunks(2) {
        assert_eq!(pair.len(), 2);
        assert_eq!(
            pair[1] - pair[0],
            16_666_666,
            "шаг дубля фронта ровно период файла: {front_pts:?}"
        );
    }

    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    let counters = stream.counters();
    assert_eq!(counters.leaked_leases, 0, "{counters:?}");
    assert_no_validation_errors(backend.context());
}

/// Спецификация единой цепочки 60 к/с без стабилизации.
fn unified_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}
