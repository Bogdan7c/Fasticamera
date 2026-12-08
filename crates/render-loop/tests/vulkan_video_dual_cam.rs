//! Сквозной RADV-тест конвейера `Dual-Cam` PiP в `render-loop` (`VD17`, сессия `video 09`):
//! * подключение `primary` (60 fps, 90°) + `secondary` (30 fps, 270°) без копий CPU и `VVL = 0/0`;
//! * композиция в живом превью и в одном видеофайле (`Card3x4`, перемещение, масштаб `18%..45%`,
//!   `MatchFrame`, свап `FrontInPip ↔ RearInPip`, зеркало `mirror_front_in_output`) с проверкой реальных пикселей;
//! * честное холодное переключение `0.6× ↔ 1×` основной камеры (`StreamInactive`): размытие только
//!   удержанной основной камеры при живой чёткой фронталке;
//! * выключение Dual-Cam и корректное освобождение всех лизингов обеих камер (`leaked_leases = 0`).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ash::vk;
use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::compositor::{BackgroundColor, CompositeViewOptions, LogicalRect};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::offscreen::{OffscreenTarget, Rgba8Image};
use gpu_vulkan::pip_compositor::{PipCardStyle, PipCompositeRequest, PipCompositor, PipLayerSource};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::test_pattern::SurfaceTransform;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
};
use lens_flip_rig::{BACK_SIZE, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, passport_for, render_config, timing_at};
use raw_frame_stream::{OfferedFrame, RawFrameLease, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    DualCamRenderConfig, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome,
    VideoProbeTargetExtent, ViewfinderCommand, ViewfinderCommandOutcome,
};
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, VideoProbeSinkBackend};
use shell_contract::sync_fence::GpuWaitFence;
use support::{Journal, fake_surface};
use video_contract::{DualCamWindowSource, NormalizedCoord, PipAspectRatio, PipGeometry, PipScale};
use viewfinder_rig::{
    BLACK_LEVEL, CellValues, FakeFrame, GRAY_TS, MANUAL_KELVIN, Returned, bggr_sample, capture_hints,
};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

#[derive(Debug, Clone)]
struct RecordedEncoderPip {
    base_blur_px: f32,
    pip_blur_px: f32,
    pip_card: PipCardStyle,
    pip_window: SourceWindow,
    base: PipLayerSource,
    pip: PipLayerSource,
}

#[derive(Debug, Default)]
struct DualCamSinkLog {
    frames: Vec<RecordedEncoderPip>,
    last_pip: Option<RecordedEncoderPip>,
}

struct DualCamHeadlessSink {
    real: Option<VideoEncoderSurfaceTarget>,
    extent: VideoProbeTargetExtent,
    pending: Option<RecordedEncoderPip>,
    log: Arc<Mutex<DualCamSinkLog>>,
}

impl DualCamHeadlessSink {
    fn new(
        context: &GpuContext,
        frame_slots: usize,
        extent: VideoProbeTargetExtent,
        log: Arc<Mutex<DualCamSinkLog>>,
    ) -> Self {
        let real = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: extent.width,
                height: extent.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            frame_slots,
        )
        .expect("headless encoder attach");
        Self {
            real: Some(real),
            extent,
            pending: None,
            log,
        }
    }
}

impl VideoProbeSinkBackend for DualCamHeadlessSink {
    fn color_mode(&self) -> VideoProbeColorMode {
        VideoProbeColorMode::Sdr8
    }

    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.extent
    }

    fn display_timing_supported(&self) -> bool {
        self.real.as_ref().is_some_and(|t| t.info().display_timing_supported)
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        self.real.as_mut().expect("target").acquire_nonblocking(frame_slot)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.real
            .as_mut()
            .expect("target")
            .record_compose(command_buffer, acquired, source, source_window)
    }

    fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        self.pending = Some(RecordedEncoderPip {
            base_blur_px: base.blur_radius_px,
            pip_blur_px: pip.blur_radius_px,
            pip_card,
            pip_window: pip.window,
            base,
            pip,
        });
        self.real
            .as_mut()
            .expect("target")
            .record_compose_pip(command_buffer, acquired, base, pip, pip_card)
    }

    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        self.real.as_mut().expect("target").collect_slot(frame_slot)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let res = self
            .real
            .as_mut()
            .expect("target")
            .queue_present(acquired, present_id, sensor_timestamp_ns);
        if res.is_ok()
            && let Some(rec) = self.pending.take()
        {
            let mut log = self.log.lock().expect("log");
            log.last_pip = Some(rec.clone());
            log.frames.push(rec);
        }
        res
    }

    fn mark_acquire_tainted(&mut self) {
        self.pending = None;
        if let Some(real) = self.real.as_mut() {
            real.mark_acquire_tainted();
        }
    }

    fn detach(mut self: Box<Self>) -> Result<(), String> {
        if let Some(real) = self.real.take() {
            real.detach().map(|_| ()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Импортёр синтетических RAW с разными цветами для тыльной (`cam2`: зелёная) и
/// фронтальной (`cam1`: левая половина прямого кадра ярко-красная, правая — ярко-синяя) камер.
struct DualCamColorImporter {
    context: GpuContext,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl DualCamColorImporter {
    fn new(context: GpuContext) -> Self {
        Self {
            context,
            entries: HashMap::new(),
            counters: ImportCacheCounters::default(),
        }
    }
}

impl CameraFrameImporter for DualCamColorImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let passport = lease.passport();
        let key = passport.sensor_timestamp.as_nanos() ^ if passport.stream.camera.as_str() == "1" { 1 } else { 0 };
        if let Some((source, last_use)) = self.entries.get_mut(&key) {
            *last_use = submission.0;
            self.counters.hits += 1;
            return Ok(source.source());
        }
        self.counters.misses += 1;
        let size = passport.stream.valid_area.size;
        let is_front = passport.stream.camera.as_str() == "1";
        let front_phase = (passport.sequence.0 % 2) == 1;
        let texels: Vec<u16> = (0..size.height)
            .flat_map(|y| {
                (0..size.width).map(move |x| {
                    let cell = if !is_front {
                        // Задняя камера: насыщенный зелёный.
                        CellValues {
                            red: 120,
                            green: 740,
                            blue: 120,
                        }
                    } else {
                        // Фронтальная камера (`Degrees270`): в прямом портрете горизонталь — ось `Y` буфера!
                        // Половина `y < h/2` (в буфере) != `y >= h/2` => после 270° левая/правая стороны
                        // заметно отличаются по R и B, чтобы проверять зеркалирование по реальным пикселям.
                        let half_b = y >= size.height / 2;
                        if half_b {
                            CellValues {
                                red: if front_phase { 120 } else { 820 },
                                green: 180,
                                blue: if front_phase { 820 } else { 120 },
                            }
                        } else {
                            CellValues {
                                red: if front_phase { 820 } else { 140 },
                                green: if front_phase { 180 } else { 740 },
                                blue: if front_phase { 120 } else { 140 },
                            }
                        }
                    };
                    bggr_sample(cell, x, y).max(BLACK_LEVEL)
                })
            })
            .collect();
        let source = SyntheticRaw16::new(&self.context, size.width, size.height, &texels)?;
        let mosaic = source.source();
        self.entries.insert(key, (source, submission.0));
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

fn offer_dual(stream: &RawFrameStream, epoch: StreamEpoch, ts_ns: i64, seq: i64, ret: &Arc<Returned>) {
    let prod = stream.producer();
    let now = std::time::Instant::now();
    prod.offer_frame(
        epoch,
        OfferedFrame {
            sensor_timestamp: camera_contract::capture_result::SensorTimestamp::from_nanos(ts_ns),
            acquire_fence: GpuWaitFence::already_signaled(),
            frame: Box::new(FakeFrame::new(ts_ns, Arc::clone(ret))),
        },
        now,
    );
    prod.offer_capture_result(
        epoch,
        camera_contract::frame_passport::FrameCaptureDetails {
            result: camera_contract::capture_result::CaptureResultMeta {
                frame_number: camera_contract::capture_result::FrameNumber(seq),
                sensor_timestamp: Some(camera_contract::capture_result::SensorTimestamp::from_nanos(ts_ns)),
                exposure_time: Some(std::time::Duration::from_millis(10)),
                sensitivity_iso: Some(400),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(std::time::Duration::from_millis(5)),
                three_a: camera_contract::three_a::ThreeAResultState::unreported(
                    camera_contract::three_a::RequestOrigin::Repeating,
                ),
            },
            color: capture_hints(),
        },
        now,
    );
}

fn pip_cfg(
    enabled: bool,
    cx: f32,
    cy: f32,
    scale: f32,
    aspect: PipAspectRatio,
    window_source: DualCamWindowSource,
    mirror_front_in_output: bool,
) -> DualCamRenderConfig {
    DualCamRenderConfig {
        enabled,
        pip: PipGeometry {
            center_x: NormalizedCoord::try_new(cx).expect("cx"),
            center_y: NormalizedCoord::try_new(cy).expect("cy"),
            width_fraction: PipScale::try_new(scale).expect("scale"),
            aspect,
            window_source,
        },
        mirror_front_in_output,
    }
}

fn render_offscreen_encoder_frame(
    context: &GpuContext,
    compositor: &mut PipCompositor,
    rec: &RecordedEncoderPip,
) -> Rgba8Image {
    let mut target = OffscreenTarget::new(context, ENCODER_EXTENT.width, ENCODER_EXTENT.height).expect("offscreen");
    target
        .render(|cb, pt| {
            compositor.record(
                cb,
                pt,
                &PipCompositeRequest {
                    transform: SurfaceTransform::Identity,
                    destination: LogicalRect::covering(vk::Extent2D {
                        width: ENCODER_EXTENT.width,
                        height: ENCODER_EXTENT.height,
                    }),
                    background: BackgroundColor::BLACK,
                    frame_slot: 0,
                    base: rec.base,
                    pip: rec.pip,
                    pip_card: rec.pip_card,
                    view: CompositeViewOptions::PASSTHROUGH,
                },
            )
        })
        .expect("offscreen render");
    let fb = target.readback().expect("readback");
    compositor.release_slot_after_fence(0).expect("release slot");
    fb
}

fn avg_patch_rgb(fb: &Rgba8Image, cx: u32, cy: u32) -> [f32; 3] {
    let mut sum = [0.0_f32; 3];
    let mut n = 0.0_f32;
    for dy in -2_i32..=2 {
        for dx in -2_i32..=2 {
            let x = (cx as i32 + dx).clamp(0, fb.width as i32 - 1) as u32;
            let y = (cy as i32 + dy).clamp(0, fb.height as i32 - 1) as u32;
            let p = fb.pixel(x, y).expect("pixel");
            sum[0] += f32::from(p[0]);
            sum[1] += f32::from(p[1]);
            sum[2] += f32::from(p[2]);
            n += 1.0;
        }
    }
    [sum[0] / n, sum[1] / n, sum[2] / n]
}

#[test]
fn dual_cam_pip_renders_preview_and_encoder_gestures_swaps_mirrors_and_cold_lens_switch() {
    let cfg = render_config();
    let primary_stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let secondary_stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let white = held_white(MANUAL_KELVIN);
    let Some(mut backend) = headless_camera_backend_with_white_or_skip(
        &cfg,
        primary_stream.viewfinder(),
        Box::new(|ctx| Ok(Box::new(DualCamColorImporter::new(ctx.clone())))),
        white,
    ) else {
        return;
    };
    backend = backend.with_secondary_camera_frames(secondary_stream.viewfinder());

    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 30), DISPLAY_SIZE)
        .expect("display surface");

    let rear_passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let front_passport = Arc::new(passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270));
    let mut primary_epoch = primary_stream.producer().begin_stream(rear_passport).epoch;
    let secondary_epoch = secondary_stream.producer().begin_stream(front_passport).epoch;
    let pri_ret = Arc::new(Returned::default());
    let sec_ret = Arc::new(Returned::default());

    let mut compositor = PipCompositor::new(backend.context(), OffscreenTarget::FORMAT, 1).expect("pip compositor");
    let mut fi = 0_u64;
    let mut seq = 1_i64;
    let mut now_ns = GRAY_TS;

    // 1. Живое превью Dual-Cam (без старта записи).
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDualCam(pip_cfg(
            true,
            0.22,
            0.22,
            0.30,
            PipAspectRatio::Card3x4,
            DualCamWindowSource::FrontInPip,
            false,
        ))),
        ViewfinderCommandOutcome::Applied
    );
    for tick in 0..4 {
        now_ns += 16_666_667;
        offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
        if tick % 2 == 0 {
            offer_dual(
                &secondary_stream,
                secondary_epoch,
                now_ns - 12_000_000,
                seq + 1000,
                &sec_ret,
            );
        }
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    let diag_preview = backend.diagnostics().camera.expect("cam");
    assert!(diag_preview.dual_cam.enabled);
    assert!(diag_preview.dual_cam.secondary_frames_rendered >= 2);
    assert!(diag_preview.dual_cam.pip_frames_composed_display >= 2);
    assert_eq!(diag_preview.dual_cam.cpu_video_frame_copies, 0);

    // 2. Запуск записи единого файла PiP (`UnifiedVideoIsp`, 60 fps).
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        backend.context(),
        usize::try_from(cfg.frames_in_flight).expect("slots"),
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    assert_eq!(
        backend.install_video_probe_sink_with_chain_for_test(sink, VideoProbeChainMode::UnifiedVideoIsp, 60, (0, 0)),
        VideoProbeCommandOutcome::Applied
    );

    for tick in 0..4 {
        now_ns += 16_666_667;
        offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
        if tick % 2 == 0 {
            offer_dual(
                &secondary_stream,
                secondary_epoch,
                now_ns - 12_000_000,
                seq + 1000,
                &sec_ret,
            );
        }
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    let rec_card1 = log.lock().expect("log").last_pip.clone().expect("pip frame 1");
    let fb_card1 = render_offscreen_encoder_frame(backend.context(), &mut compositor, &rec_card1);
    let pip_cx1 = rec_card1.pip_card.rect.x + rec_card1.pip_card.rect.width / 2;
    let pip_cy1 = rec_card1.pip_card.rect.y + rec_card1.pip_card.rect.height / 2;
    let px_in_pip1 = avg_patch_rgb(&fb_card1, pip_cx1, pip_cy1);
    let px_outside1 = avg_patch_rgb(&fb_card1, ENCODER_EXTENT.width - 20, 20);
    assert!(
        px_outside1[1] > px_outside1[0] + 30.0 && px_outside1[1] > px_outside1[2] + 30.0,
        "фон должен быть от зелёной задней камеры: {px_outside1:?}"
    );
    assert!(
        px_in_pip1[1] < px_in_pip1[0].max(px_in_pip1[2]),
        "внутри PiP должна быть фронтальная камера (не зелёный фон): {px_in_pip1:?}"
    );

    // 3. Перемещение PiP в противоположный угол и увеличение 0.18 -> 0.45 + MatchFrame.
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDualCam(pip_cfg(
            true,
            0.78,
            0.78,
            0.45,
            PipAspectRatio::MatchFrame,
            DualCamWindowSource::FrontInPip,
            false,
        ))),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..2 {
        now_ns += 16_666_667;
        offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    let rec_moved = log.lock().expect("log").last_pip.clone().expect("moved pip");
    let fb_moved = render_offscreen_encoder_frame(backend.context(), &mut compositor, &rec_moved);
    let old_spot = avg_patch_rgb(&fb_moved, pip_cx1, pip_cy1);
    assert!(
        old_spot[1] > old_spot[0] + 30.0,
        "прежнее место PiP должно стать зелёной задней камерой: {old_spot:?}"
    );
    // В буфере кодера (альбом `90°`) MatchFrame `9:16` проецируется в альбомную `16:9`.
    let moved_buf_aspect = rec_moved.pip_card.rect.width as f32 / rec_moved.pip_card.rect.height as f32;
    assert!(
        (moved_buf_aspect - (16.0 / 9.0)).abs() < 0.08,
        "MatchFrame aspect={moved_buf_aspect}"
    );

    // 4. Двойной тап — свап `RearInPip`: фон становится фронталкой, PiP становится зелёным тылом.
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDualCam(pip_cfg(
            true,
            0.50,
            0.50,
            0.35,
            PipAspectRatio::Card3x4,
            DualCamWindowSource::RearInPip,
            false,
        ))),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..2 {
        now_ns += 16_666_667;
        offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    let rec_swapped = log.lock().expect("log").last_pip.clone().expect("swapped pip");
    let fb_swapped = render_offscreen_encoder_frame(backend.context(), &mut compositor, &rec_swapped);
    let pip_swap_c = avg_patch_rgb(
        &fb_swapped,
        rec_swapped.pip_card.rect.x + rec_swapped.pip_card.rect.width / 2,
        rec_swapped.pip_card.rect.y + rec_swapped.pip_card.rect.height / 2,
    );
    let bg_swapped = avg_patch_rgb(&fb_swapped, 20, 20);
    assert!(
        pip_swap_c[1] > pip_swap_c[0] + 30.0,
        "при RearInPip в окошке должен быть зелёный тыл: {pip_swap_c:?}"
    );
    assert!(
        bg_swapped[1] < bg_swapped[0].max(bg_swapped[2]),
        "при RearInPip фон должен быть фронтальной камерой: {bg_swapped:?}"
    );

    // 5. Проверка зеркала `mirror_front_in_output`: сдвигаем асимметричную R/B фронталку обратно в PiP и включаем зеркало.
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDualCam(pip_cfg(
            true,
            0.50,
            0.50,
            0.40,
            PipAspectRatio::Card3x4,
            DualCamWindowSource::FrontInPip,
            false,
        ))),
        ViewfinderCommandOutcome::Applied
    );
    now_ns += 16_666_667;
    offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
    seq += 1;
    assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
    fi += 1;
    let rec_unmirrored = log.lock().expect("log").last_pip.clone().expect("unmirrored");
    let fb_unmirrored = render_offscreen_encoder_frame(backend.context(), &mut compositor, &rec_unmirrored);
    assert_eq!(rec_unmirrored.pip_window.mirror(), HorizontalMirror::Off);

    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDualCam(pip_cfg(
            true,
            0.50,
            0.50,
            0.40,
            PipAspectRatio::Card3x4,
            DualCamWindowSource::FrontInPip,
            true,
        ))),
        ViewfinderCommandOutcome::Applied
    );
    now_ns += 16_666_667;
    offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
    seq += 1;
    assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
    fi += 1;
    let rec_mirrored = log.lock().expect("log").last_pip.clone().expect("mirrored");
    let fb_mirrored = render_offscreen_encoder_frame(backend.context(), &mut compositor, &rec_mirrored);
    assert_eq!(rec_mirrored.pip_window.mirror(), HorizontalMirror::On);
    // Вдоль горизонтали прямого портрета (= ось Y буфера) верхняя/нижняя четверть карточки меняется между R и B.
    let top_q = avg_patch_rgb(
        &fb_unmirrored,
        rec_unmirrored.pip_card.rect.x + rec_unmirrored.pip_card.rect.width / 2,
        rec_unmirrored.pip_card.rect.y + rec_unmirrored.pip_card.rect.height / 4,
    );
    let top_q_mir = avg_patch_rgb(
        &fb_mirrored,
        rec_mirrored.pip_card.rect.x + rec_mirrored.pip_card.rect.width / 2,
        rec_mirrored.pip_card.rect.y + rec_mirrored.pip_card.rect.height / 4,
    );
    assert!(
        (top_q[0] - top_q_mir[0]).abs() > 40.0 || (top_q[2] - top_q_mir[2]).abs() > 40.0,
        "зеркалирование в файле должно отразить половины фронталки: unmir={top_q:?}, mir={top_q_mir:?}"
    );

    // 6. Холодное переключение `0.6× ↔ 1×` основной камеры (`StreamInactive` на 10 тиках, фронталка живая).
    let frames_before_switch = log.lock().expect("log").frames.len();
    primary_stream.producer().end_stream(primary_epoch);
    for tick in 0..10 {
        now_ns += 16_666_667;
        if tick % 2 == 0 {
            offer_dual(
                &secondary_stream,
                secondary_epoch,
                now_ns - 5_000_000,
                seq + 1000,
                &sec_ret,
            );
        }
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    let has_selective_blur = {
        let guard = log.lock().expect("log");
        guard.frames[frames_before_switch..]
            .iter()
            .any(|f| f.base_blur_px > 1.0 && f.pip_blur_px == 0.0)
    };
    assert!(
        has_selective_blur,
        "в паузе холодного переключения 0.6×↔1× размываться должен ТОЛЬКО фон (основная), PiP остаётся чётким"
    );
    // Снова открываем основную камеру `"3"` (`0.6×`).
    let uw_passport = Arc::new(passport_for("3", BACK_SIZE, SensorOrientation::Degrees90));
    primary_epoch = primary_stream.producer().begin_stream(uw_passport).epoch;
    for _ in 0..3 {
        now_ns += 16_666_667;
        offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    assert_eq!(
        log.lock()
            .expect("log")
            .last_pip
            .as_ref()
            .expect("post switch")
            .base_blur_px,
        0.0
    );

    // 7. Отключение записи и Dual-Cam + проверка отсутствия утечек и ошибок VVL.
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::Applied
    );
    assert_eq!(
        backend.apply_viewfinder_command(ViewfinderCommand::SetDualCam(DualCamRenderConfig::default())),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..3 {
        now_ns += 16_666_667;
        offer_dual(&primary_stream, primary_epoch, now_ns - 10_000_000, seq, &pri_ret);
        seq += 1;
        assert_presented_or_skipped(backend.render_and_present(timing_at(fi, now_ns)));
        fi += 1;
    }
    primary_stream.producer().end_stream(primary_epoch);
    secondary_stream.producer().end_stream(secondary_epoch);
    assert!(backend.detach().is_some());

    let pri_c = primary_stream.counters();
    let sec_c = secondary_stream.counters();
    let final_diag = backend.diagnostics().camera.expect("cam");
    assert_eq!(pri_c.leaked_leases, 0, "primary={pri_c:?}");
    assert_eq!(sec_c.leaked_leases, 0, "secondary={sec_c:?}");
    assert_eq!(final_diag.dual_cam.secondary_leases_leaked_on_teardown, 0);
    assert_eq!(final_diag.dual_cam.cpu_video_frame_copies, 0);
    assert!(final_diag.dual_cam.pip_frames_composed_encoder > 10);
    assert_no_validation_errors(backend.context());
}
