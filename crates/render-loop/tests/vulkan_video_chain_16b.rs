//! Сквозные GPU-тесты единой видеоцепочки `16b` поверх настоящего `VulkanDisplayBackend` (RADV):
//! * один проход `VideoFastIsp` (без повторного вызова `ViewfinderIsp` и без второго шумодава);
//! * асимметричные 4 квадранта подтверждают верную ориентацию и альбомного выхода кодера (`Identity`),
//!   и портретного превью экрана (`SourceRotation` по `SensorOrientation::Degrees90`) против `ViewfinderIsp`;
//! * профили `Video1080p`/`Video4k30`/`Video4k60`, смена `DenoiseStrength` на лету, основа `Legacy`,
//!   переключение на `ViewfinderDenoiseMode::Off` (`ViewfinderFrontPass → VideoFastIsp`) и очистка VRAM на `Detach`.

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

use std::collections::HashMap;
use std::sync::Arc;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::source_window::{HorizontalMirror, SourceRotation, SourceWindow};
use raw_frame_stream::{RawFrameLease, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend;
use render_loop::config::{
    AutoPolicyPreset, DenoiseStrength, DisplayColorConfig, RenderLoopConfig, ToneBaseChoice, ViewfinderConfig,
    ViewfinderDenoiseAlignment, ViewfinderDenoiseConfig, ViewfinderDenoiseMode, ViewfinderDenoisePolicy,
    ViewfinderToneConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{
    ActiveWarpGridSlot, RecordBoundary, StabilizationMarginCells, StabilizationRequest, VideoDenoiseProfile,
    VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome,
    VideoProbeTargetExtent, VideoStabilizationAttachConfig, ViewfinderCommand, ViewfinderCommandOutcome,
    ViewfinderMosaicPath, ViewfinderPreviewScale,
};
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, VulkanDisplayBackend};
use shell_contract::surface::SurfaceSize;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_spec, attach_encoder_command, stop_and_disarm};
use viewfinder_rig::{
    BLACK_LEVEL, CellValues, GRAY_TS, MANUAL_KELVIN, Returned, bggr_sample, offer, stream_passport, timing,
};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

const SENSOR_SIZE: PixelSize = PixelSize::new(160, 120);
const VIDEO_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
const DISPLAY_SIZE: SurfaceSize = SurfaceSize {
    width_px: 96,
    height_px: 160,
};

struct QuadrantImporter {
    context: GpuContext,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl QuadrantImporter {
    fn new(context: GpuContext) -> Self {
        Self {
            context,
            entries: HashMap::new(),
            counters: ImportCacheCounters::default(),
        }
    }
}

fn quadrant_cell(x: u32, y: u32) -> CellValues {
    let right = x >= SENSOR_SIZE.width / 2;
    let bottom = y >= SENSOR_SIZE.height / 2;
    match (right, bottom) {
        // Левый верх: красный; правый верх: зелёный; левый низ: синий; правый низ: жёлтый.
        (false, false) => CellValues {
            red: 720,
            green: 140,
            blue: 120,
        },
        (true, false) => CellValues {
            red: 130,
            green: 720,
            blue: 130,
        },
        (false, true) => CellValues {
            red: 120,
            green: 140,
            blue: 720,
        },
        (true, true) => CellValues {
            red: 700,
            green: 620,
            blue: 120,
        },
    }
}

impl CameraFrameImporter for QuadrantImporter {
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
        let texels: Vec<u16> = (0..SENSOR_SIZE.height)
            .flat_map(|y| {
                (0..SENSOR_SIZE.width).map(move |x| {
                    let cell = quadrant_cell(x, y);
                    bggr_sample(cell, x, y).max(BLACK_LEVEL)
                })
            })
            .collect();
        let source = SyntheticRaw16::new(&self.context, SENSOR_SIZE.width, SENSOR_SIZE.height, &texels)?;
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

fn quadrant_passport(orientation: SensorOrientation) -> camera_contract::frame_passport::StreamPassport {
    let mut passport = stream_passport();
    passport.buffer_size = SENSOR_SIZE;
    passport.valid_area = PixelRect {
        left: 0,
        top: 0,
        size: SENSOR_SIZE,
    };
    passport.sensor_area = camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(SENSOR_SIZE);
    passport.sensor_orientation = orientation;
    passport
}

fn render_config(mosaic_path: ViewfinderMosaicPath, tone: ViewfinderToneConfig) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            mosaic_path,
            preview_scale: ViewfinderPreviewScale::ScreenSize,
            tone,
            denoise: ViewfinderDenoiseConfig {
                mode: ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
                alignment: ViewfinderDenoiseAlignment::GyroAndImage,
                policy: ViewfinderDenoisePolicy::Auto {
                    preset: AutoPolicyPreset::Balanced,
                },
                ..ViewfinderDenoiseConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

type QuadrantRig = (
    VulkanDisplayBackend,
    RawFrameStream,
    StreamEpoch,
    Arc<Returned>,
    Arc<Journal>,
);

fn start_quadrant_backend(config: &RenderLoopConfig, orientation: SensorOrientation) -> Option<QuadrantRig> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let white = held_white(MANUAL_KELVIN);
    let mut backend = headless_camera_backend_with_white_or_skip(
        config,
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(QuadrantImporter::new(context.clone())))),
        white,
    )?;
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 1), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(quadrant_passport(orientation));
    let epoch = stream.producer().begin_stream(passport).epoch;
    Some((backend, stream, epoch, Arc::new(Returned::default()), journal))
}

fn drive_frames(
    backend: &mut VulkanDisplayBackend,
    stream: &RawFrameStream,
    epoch: StreamEpoch,
    returned: &Arc<Returned>,
    frame_idx: &mut u64,
    seq: &mut i64,
    count: usize,
) {
    for _ in 0..count {
        let ts = GRAY_TS + 16_666_667 * *seq;
        offer(stream, epoch, ts, *seq, returned);
        *seq += 1;
        let before = backend
            .diagnostics()
            .viewfinder
            .map_or(0, |v| v.counters.frames_processed);
        let mut reached = false;
        for _ in 0..16 {
            assert_presented_or_skipped(backend.render_with_video_steps(timing(*frame_idx)));
            *frame_idx += 1;
            let now = backend
                .diagnostics()
                .viewfinder
                .map_or(0, |v| v.counters.frames_processed);
            if now > before {
                reached = true;
                break;
            }
        }
        assert!(reached, "кадр не прошёл конвейер");
    }
    // Несколько пустых перекомпоновок дожидаются сборки всех слотов кольца (`unified_frames_rendered`).
    for _ in 0..3 {
        assert_presented_or_skipped(backend.render_with_video_steps(timing(*frame_idx)));
        *frame_idx += 1;
    }
}

fn mean_region(pixels: &[[f32; 4]], width: u32, x0: u32, y0: u32, w: u32, h: u32) -> [f32; 3] {
    let mut sum = [0.0_f64; 3];
    let mut n = 0_u64;
    for y in y0..(y0 + h) {
        for x in x0..(x0 + w) {
            let p = pixels[(y * width + x) as usize];
            for c in 0..3 {
                sum[c] += f64::from(p[c]);
            }
            n += 1;
        }
    }
    [
        (sum[0] / n as f64) as f32,
        (sum[1] / n as f64) as f32,
        (sum[2] / n as f64) as f32,
    ]
}

fn assert_quadrant_colors(tl: [f32; 3], tr: [f32; 3], bl: [f32; 3], br: [f32; 3], label: &str) {
    // Ожидаем: TL=красный, TR=зелёный, BL=синий, BR=тёплый жёлтый.
    assert!(
        tl[0] > tl[1] + 0.1 && tl[0] > tl[2] + 0.1,
        "{label} TL не красный: {tl:?}"
    );
    assert!(
        tr[1] > tr[0] + 0.1 && tr[1] > tr[2] + 0.1,
        "{label} TR не зелёный: {tr:?}"
    );
    assert!(
        bl[2] > bl[0] + 0.1 && bl[2] > bl[1] + 0.1,
        "{label} BL не синий: {bl:?}"
    );
    assert!(
        br[0] > br[2] + 0.1 && br[1] > br[2] + 0.1,
        "{label} BR не жёлтый: {br:?}"
    );
}

#[test]
fn unified_video_chain_single_pass_feeds_encoder_and_matches_upright_viewfinder_orientation() {
    let cfg = render_config(ViewfinderMosaicPath::CleanedMosaic, ViewfinderToneConfig::default());

    // 1. Эталон `ViewfinderIsp` на том же асимметричном сенсоре при `Degrees90`.
    let Some((mut vf_backend, vf_stream, vf_epoch, vf_ret, _)) =
        start_quadrant_backend(&cfg, SensorOrientation::Degrees90)
    else {
        return;
    };
    let mut fi = 0;
    let mut seq = 1;
    drive_frames(&mut vf_backend, &vf_stream, vf_epoch, &vf_ret, &mut fi, &mut seq, 3);
    let vf_img = vf_backend.read_viewfinder_image().expect("read").expect("vf image");
    assert!(
        vf_img.height > vf_img.width,
        "портретное превью ViewfinderIsp: {vf_img:?}"
    );
    // При повороте сенсора 90° CW: TL_upright = BL_sensor(синий), TR_upright = TL_sensor(красный),
    // BL_upright = BR_sensor(жёлтый), BR_upright = TR_sensor(зелёный).
    let vf_tl = mean_region(&vf_img.pixels, vf_img.width, 4, 4, 8, 8);
    let vf_tr = mean_region(&vf_img.pixels, vf_img.width, vf_img.width - 12, 4, 8, 8);
    let vf_bl = mean_region(&vf_img.pixels, vf_img.width, 4, vf_img.height - 12, 8, 8);
    let vf_br = mean_region(
        &vf_img.pixels,
        vf_img.width,
        vf_img.width - 12,
        vf_img.height - 12,
        8,
        8,
    );
    vf_stream.producer().end_stream(vf_epoch);
    assert!(vf_backend.detach().is_some());
    assert_no_validation_errors(vf_backend.context());
    drop(vf_backend);

    // 2. Единая видеоцепочка `16b`: один проход `VideoFastIsp`, `ViewfinderIsp` НЕ запускается!
    let Some((mut backend, stream, epoch, ret, journal)) = start_quadrant_backend(&cfg, SensorOrientation::Degrees90)
    else {
        return;
    };
    let spec = render_loop::viewfinder::VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
        ..arm_spec(
            VIDEO_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    };
    arm(&mut backend, spec);
    let attach = attach_encoder_command(&mut backend, &journal, 2, &spec, START_AT_ANY_FRAME);
    assert_eq!(attach, VideoProbeCommandOutcome::Applied);

    let mut fi = 0;
    let mut seq = 1;
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 4);

    let diag = backend.diagnostics().viewfinder.expect("diag");
    let vp = &diag.video_probe;
    assert!(vp.active);
    assert_eq!(vp.chain_mode, Some(VideoProbeChainMode::UnifiedVideoIsp));
    assert_eq!(vp.video_output_extent, Some(VIDEO_EXTENT));
    assert_eq!(vp.video_denoise_profile, Some(VideoDenoiseProfile::Video1080p));
    assert!(
        vp.unified_frames_rendered >= 4,
        "unified={}",
        vp.unified_frames_rendered
    );
    assert_eq!(vp.frames_composed, 4);
    assert_eq!(vp.drops_encoder_error, 0);

    // Ключевой инвариант: второй проход `ViewfinderIsp` не выполнялся ни разу.
    assert!(
        backend.read_viewfinder_image().expect("read").is_none(),
        "при UnifiedVideoIsp ViewfinderIsp не должен запускаться"
    );

    // Альбомный `VideoOutputImage` для кодера сохраняет 4 квадранта сенсора.
    let v_out = backend.read_video_output_image().expect("v_out").expect("some");
    assert_eq!((v_out.width, v_out.height), (VIDEO_EXTENT.width, VIDEO_EXTENT.height));
    let enc_tl = mean_region(&v_out.pixels, v_out.width, 8, 6, 16, 12);
    let enc_tr = mean_region(&v_out.pixels, v_out.width, v_out.width - 24, 6, 16, 12);
    let enc_bl = mean_region(&v_out.pixels, v_out.width, 8, v_out.height - 18, 16, 12);
    let enc_br = mean_region(&v_out.pixels, v_out.width, v_out.width - 24, v_out.height - 18, 16, 12);
    assert_quadrant_colors(enc_tl, enc_tr, enc_bl, enc_br, "encoder landscape VideoOutputImage");

    // Проверяем портретную композицию `SourceRotation::Rotate90Cw`: её 4 угла совпадают с `ViewfinderIsp`.
    let rot_win = SourceWindow::of_content(ash::vk::Extent2D {
        width: v_out.width,
        height: v_out.height,
    })
    .with_rotation(SourceRotation::Rotate90Cw)
    .with_mirror(HorizontalMirror::Off);
    let upright = rot_win.upright_content();
    assert_eq!((upright.width, upright.height), (v_out.height, v_out.width));
    // Проверяем математику поворота через `texel_at_with_flags` на реальных пикселях `v_out` и
    // убеждаемся в точном совпадении углов с эталонным `ViewfinderIsp`.
    let (mapping, flags) = rot_win.compositor_mapping();
    let sample_at = |rx: f32, ry: f32| {
        let [tx, ty] = mapping.texel_at_with_flags([rx, ry], flags);
        let ix = (tx.floor() as u32).min(v_out.width - 1);
        let iy = (ty.floor() as u32).min(v_out.height - 1);
        v_out.pixels[(iy * v_out.width + ix) as usize]
    };
    let disp_tl = sample_at(0.15, 0.15);
    let disp_tr = sample_at(0.85, 0.15);
    let disp_bl = sample_at(0.15, 0.85);
    let disp_br = sample_at(0.85, 0.85);
    for (name, actual, expected) in [
        ("TL", disp_tl, vf_tl),
        ("TR", disp_tr, vf_tr),
        ("BL", disp_bl, vf_bl),
        ("BR", disp_br, vf_br),
    ] {
        // Одинаковый доминирующий канал в каждом углу.
        let dom_a = (0..3).max_by(|a, b| actual[*a].total_cmp(&actual[*b])).unwrap();
        let dom_e = (0..3).max_by(|a, b| expected[*a].total_cmp(&expected[*b])).unwrap();
        assert_eq!(dom_a, dom_e, "угол {name}: display={actual:?}, viewfinder={expected:?}");
    }

    // Стоп + снятие взвода освобождают `VideoOutputImage` и возвращают кадры на `ViewfinderIsp`.
    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    assert!(backend.read_video_output_image().expect("read").is_none());
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 2);
    assert!(backend.read_viewfinder_image().expect("vf").is_some());

    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
}

#[test]
fn unified_video_chain_supports_profiles_live_strength_legacy_tone_and_off_fallback() {
    let tone = ViewfinderToneConfig {
        base: ToneBaseChoice::Legacy,
        ..ViewfinderToneConfig::default()
    };
    let cfg = render_config(ViewfinderMosaicPath::Fused, tone);
    let Some((mut backend, stream, epoch, ret, journal)) = start_quadrant_backend(&cfg, SensorOrientation::Degrees0)
    else {
        return;
    };

    // Проверяет выбор профилей 4K60 / 4K30 / 1080p при Attach.
    for (extent, fps, expected_profile) in [
        (
            VideoProbeTargetExtent {
                width: 3840,
                height: 2160,
            },
            VideoFps::Fps60,
            VideoDenoiseProfile::Video4k60,
        ),
        (
            VideoProbeTargetExtent {
                width: 3840,
                height: 2160,
            },
            VideoFps::Fps30,
            VideoDenoiseProfile::Video4k30,
        ),
        (
            VideoProbeTargetExtent {
                width: 1920,
                height: 1080,
            },
            VideoFps::Fps60,
            VideoDenoiseProfile::Video1080p,
        ),
    ] {
        let spec = arm_spec(
            extent,
            VideoProbeColorMode::Sdr8,
            fps,
            VideoProbeChainMode::UnifiedVideoIsp,
        );
        arm(&mut backend, spec);
        let out = attach_encoder_command(&mut backend, &journal, 10, &spec, START_AT_ANY_FRAME);
        assert_eq!(out, VideoProbeCommandOutcome::Applied);
        let vp = backend.diagnostics().viewfinder.expect("diag").video_probe;
        assert_eq!(vp.video_denoise_profile, Some(expected_profile));
        stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    }

    // Боевой прогон `Legacy` тона + активный шумодав + смена DenoiseStrength + переключение на Off (FrontPass → VideoFastIsp).
    let spec = arm_spec(
        VIDEO_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps30,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    arm(&mut backend, spec);
    assert_eq!(
        attach_encoder_command(&mut backend, &journal, 11, &spec, START_AT_ANY_FRAME),
        VideoProbeCommandOutcome::Applied
    );

    let mut fi = 0;
    let mut seq = 1;
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 2);
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDenoiseStrength(DenoiseStrength::Strong)),
        ViewfinderCommandOutcome::Applied
    );
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 2);
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Off)),
        ViewfinderCommandOutcome::Applied
    );
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 2);

    let diag = backend.diagnostics().viewfinder.expect("diag");
    assert!(diag.video_probe.unified_frames_rendered >= 6);
    assert_eq!(diag.video_probe.frames_composed, 6);
    assert!(backend.read_video_output_image().expect("read").is_some());
    assert!(backend.read_viewfinder_image().expect("read").is_none());

    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
}

#[test]
fn stabilized_video_chain_buffers_look_ahead_warps_and_writes_natural_tail_on_stop() {
    use video_contract::{HorizonBehavior, StabilizationMode};
    use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode};

    let cfg = render_config(ViewfinderMosaicPath::CleanedMosaic, ViewfinderToneConfig::default());
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_look_ahead_frames: 5,
        ..RawFrameStreamConfig::default()
    });
    let active_warp_slot = ActiveWarpGridSlot::default();
    let white = held_white(MANUAL_KELVIN);
    let Some(mut backend) = headless_camera_backend_with_white_or_skip(
        &cfg,
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(QuadrantImporter::new(context.clone())))),
        white,
    ) else {
        return;
    };
    let denoise_rt = render_loop::vulkan_backend::ViewfinderDenoiseRuntime {
        active_warp_slot: active_warp_slot.clone(),
        ..Default::default()
    };
    backend = backend.with_denoise_runtime(denoise_rt);

    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 30), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(quadrant_passport(SensorOrientation::Degrees90));
    let epoch = stream.producer().begin_stream(passport).epoch;
    let ret = Arc::new(Returned::default());

    let spec = render_loop::viewfinder::VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: StabilizationMode::Action,
            look_ahead_frames: 5,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            ..Default::default()
        }),
        ..arm_spec(
            VIDEO_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    };
    arm(&mut backend, spec);
    assert_eq!(
        attach_encoder_command(&mut backend, &journal, 31, &spec, START_AT_ANY_FRAME),
        VideoProbeCommandOutcome::Applied
    );

    let mut fi = 0_u64;
    let mut seq = 1_i64;
    // Первые 5 кадров накапливаются в LookAheadQueue (кодеру 0, утечек 0).
    for _ in 0..5 {
        offer(&stream, epoch, GRAY_TS + 16_666_667 * seq, seq, &ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_with_video_steps(timing(fi)));
        fi += 1;
    }
    let mid_vp = backend.diagnostics().viewfinder.expect("diag").video_probe;
    assert!(mid_vp.stabilization_active);
    assert_eq!(mid_vp.stabilizer_buffered_frames, 5);
    assert_eq!(mid_vp.frames_composed, 0);
    assert_eq!(mid_vp.cpu_video_frame_copies, 0);

    // Кадры 6..8 проталкивают 3 стабилизированных кадра в VideoFastIsp + кодер и заполняют ActiveWarpGridSlot.
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 3);
    let pre_detach_vp = backend.diagnostics().viewfinder.expect("diag").video_probe;
    assert_eq!(pre_detach_vp.frames_composed, 3);
    assert_eq!(pre_detach_vp.stabilizer_buffered_frames, 5);
    assert!(active_warp_slot.snapshot().is_some());

    // Стоп с границей на последнем снятом кадре (8): хвост look-ahead дописывают СЛЕДУЮЩИЕ кадры камеры
    // (без принудительного `flush`) — после 5 новых кадров записан кадр границы, кодер отключается сам.
    let ends_at = RecordBoundary::from_nanos(GRAY_TS + 16_666_667 * 8);
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::DetachEncoder { ends_at }),
        VideoProbeCommandOutcome::Applied
    );
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 5);
    let after_vp = backend.diagnostics().viewfinder.expect("diag").video_probe;
    assert_eq!(after_vp.frames_composed, 8, "хвост 4..8 записан до кадра границы");
    let last = after_vp.submitted_stamps.last().expect("stamp");
    assert_eq!(
        last.sensor_timestamp_ns,
        ends_at.as_nanos(),
        "последний кадр файла — кадр границы"
    );
    assert!(!after_vp.active, "кодер отключился после кадра границы");
    assert_eq!(after_vp.phase, VideoPathPhase::Armed, "превью видео живёт после стопа");
    assert_eq!(after_vp.stop_tail_timeouts, 0);
    assert_eq!(after_vp.cpu_video_frame_copies, 0);

    // Снятие взвода возвращает окно look-ahead (кадры 9..13) камере нетронутым.
    video_path_rig::disarm_and_settle(&mut backend);
    assert!(active_warp_slot.snapshot().is_none());

    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_eq!(
        ret.0.lock().expect("lock").len(),
        13,
        "все 13 лизингов возвращены камере"
    );
    assert_no_validation_errors(backend.context());
}

/// Нажатие записи не даёт скачка: взведённая цепочка уже считает картинку файла, подключение кодера не
/// меняет ни выход видео-ISP, ни его геометрию (асимметричный сюжет ловит сдвиг и поворот).
#[test]
fn record_press_keeps_unified_output_image_identical_on_asymmetric_scene() {
    let cfg = render_config(ViewfinderMosaicPath::CleanedMosaic, ViewfinderToneConfig::default());
    let Some((mut backend, stream, epoch, ret, journal)) = start_quadrant_backend(&cfg, SensorOrientation::Degrees90)
    else {
        return;
    };
    let spec = arm_spec(
        VIDEO_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    arm(&mut backend, spec);
    let mut fi = 0;
    let mut seq = 1;
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 3);
    let before = backend.read_video_output_image().expect("read").expect("armed output");
    let corner = |img: &render_loop::vulkan_backend::ViewfinderReadback, x: u32, y: u32| {
        mean_region(&img.pixels, img.width, x, y, 8, 8)
    };
    let before_tl = corner(&before, 4, 4);
    let before_br = corner(&before, before.width - 12, before.height - 12);
    assert!(
        before_tl.iter().zip(&before_br).any(|(tl, br)| (tl - br).abs() > 0.1),
        "сюжет асимметричный: {before_tl:?} vs {before_br:?}"
    );

    assert_eq!(
        attach_encoder_command(&mut backend, &journal, 40, &spec, START_AT_ANY_FRAME),
        VideoProbeCommandOutcome::Applied
    );
    drive_frames(&mut backend, &stream, epoch, &ret, &mut fi, &mut seq, 3);
    let after = backend
        .read_video_output_image()
        .expect("read")
        .expect("recording output");
    assert_eq!((before.width, before.height), (after.width, after.height));
    for (label, x, y) in [
        ("TL", 4, 4),
        ("TR", before.width - 12, 4),
        ("BL", 4, before.height - 12),
        ("BR", before.width - 12, before.height - 12),
    ] {
        let was = corner(&before, x, y);
        let now = corner(&after, x, y);
        assert!(
            was.iter().zip(&now).all(|(a, b)| (a - b).abs() < 1e-3),
            "{label}: картинка файла не сдвинулась при нажатии записи: {was:?} -> {now:?}"
        );
    }
    let vp = backend.diagnostics().viewfinder.expect("diag").video_probe;
    assert_eq!(vp.frames_composed, 3, "кодер получил кадры после нажатия");

    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
}
