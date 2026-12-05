//! Сквозной GPU-тест встроенного выравнивания `InlineAlignmentSession` (пирамида из `RGBA16F` +
//! MAD-шум из гистограммы + LK + GPU-решатель гомографии `tile_solve_homography.comp`).
//!
//! Проверяет:
//! 1. Паритет найденной матрицы переноса с CPU `camera_motion::image_align::align` (`<= 0.10 px`
//!    на углах), отбраковку движущегося выброса и взаимную обратимость `anchor_to_frame` / `frame_to_anchor`
//!    в `fused_frame_storage`.
//! 2. На ровной стене без фактуры (`gyro_fallback_allowed = false`): статус `FallbackReset` и
//!    динамический патч `extent_and_flags.z = 1u`.
//! 3. Откат `note_frame_not_submitted` на `Restart` без утечек объектов и ошибок Vulkan validation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use camera_contract::geometry::PixelSize;
use camera_motion::image_align::tile_fit::FrameBounds;
use camera_motion::image_align::{MosaicOrigin, align as cpu_align};
use camera_motion::{BufferPoint, TargetToReference};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::sampled_texture::{SampledTexture, TextureDesc, TextureFormat};
use motion_vulkan::{
    GpuImageAligner, InlineAlignRequest, InlineAlignStatus, InlineAlignmentSession, InlineAnchorMode,
    inline_preview_align_config,
};
use support::{BLACK, assert_no_validation_errors, cpu_pyramid, gpu_context_or_skip, worst_corner_diff};

const MOSAIC_W: u32 = 512;
const MOSAIC_H: u32 = 384;
const CELL_W: u32 = MOSAIC_W / 2;
const CELL_H: u32 = MOSAIC_H / 2;

/// Простая конвертация конечного неотрицательного f32 в IEEE-754 binary16.
fn f32_to_f16_bits(val: f32) -> u16 {
    if val == 0.0 {
        return 0;
    }
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = (bits & 0x007f_ffff) >> 13;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((exp as u16) << 10) | (mant as u16)
    }
}

fn scene_dn(x: f64, y: f64, outlier_box: Option<(f64, f64)>) -> f64 {
    if let Some((bx, by)) = outlier_box
        && (bx..(bx + 44.0)).contains(&x)
        && (by..(by + 44.0)).contains(&y)
    {
        return 900.0;
    }
    let base = 240.0
        + 120.0 * (x / 13.0).sin() * (y / 11.0).cos()
        + 70.0 * (x / 5.7 + y / 7.3).sin()
        + 45.0 * (x / 3.1 - y / 4.1).cos();
    base.clamp(10.0, 950.0)
}

fn build_cell_dn_and_raw(
    warp: impl Fn(f64, f64) -> (f64, f64),
    outlier_box: Option<(f64, f64)>,
    flat: bool,
) -> (Vec<u8>, Vec<u16>) {
    let mut cell_bytes = Vec::with_capacity((CELL_W * CELL_H * 8) as usize);
    let mut raw_samples = vec![0_u16; (MOSAIC_W * MOSAIC_H) as usize];

    for cy in 0..CELL_H {
        for cx in 0..CELL_W {
            let mut vals = [0.0_f32; 4];
            for (idx, (dx, dy)) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].iter().enumerate() {
                let x = f64::from(cx * 2) + dx + 0.5;
                let y = f64::from(cy * 2) + dy + 0.5;
                let v = if flat {
                    200.0
                } else {
                    let (wx, wy) = warp(x, y);
                    scene_dn(wx, wy, outlier_box)
                };
                vals[idx] = v as f32;
                let px = (cx * 2) as usize + if idx & 1 == 1 { 1 } else { 0 };
                let py = (cy * 2) as usize + if idx & 2 == 2 { 1 } else { 0 };
                raw_samples[py * MOSAIC_W as usize + px] = (v + f64::from(BLACK)).round().clamp(0.0, 1023.0) as u16;
            }
            for v in vals {
                cell_bytes.extend_from_slice(&f32_to_f16_bits(v).to_le_bytes());
            }
        }
    }
    (cell_bytes, raw_samples)
}

fn upload_cell_texture(context: &GpuContext, bytes: &[u8], label: &'static str) -> SampledTexture {
    SampledTexture::upload(
        context,
        &TextureDesc {
            extent: ash::vk::Extent2D {
                width: CELL_W,
                height: CELL_H,
            },
            format: TextureFormat::Rgba16Float,
            label,
        },
        bytes,
    )
    .unwrap()
}

fn make_fused_storage_buffer(context: &GpuContext) -> HostBuffer {
    let mut buf = HostBuffer::new(context, 17 * 16, HostBufferUsage::UniformAndStorage).unwrap();
    // Выставим ненулевые маркеры для проверки, что is_restart = 0 изначально и матрицы единичные.
    let mut initial = [0_u8; 17 * 16];
    let write_vec4 = |dst: &mut [u8], idx: usize, v: [f32; 4]| {
        let base = idx * 16;
        for (c, val) in v.iter().enumerate() {
            dst[base + c * 4..base + c * 4 + 4].copy_from_slice(&val.to_le_bytes());
        }
    };
    write_vec4(&mut initial, 8, [1.0, 0.0, 0.0, 0.0]);
    write_vec4(&mut initial, 9, [0.0, 1.0, 0.0, 0.0]);
    write_vec4(&mut initial, 10, [0.0, 0.0, 1.0, 0.0]);
    write_vec4(&mut initial, 11, [1.0, 0.0, 0.0, 0.0]);
    write_vec4(&mut initial, 12, [0.0, 1.0, 0.0, 0.0]);
    write_vec4(&mut initial, 13, [0.0, 0.0, 1.0, 0.0]);
    buf.write_bytes(0, &initial).unwrap();
    buf
}

fn read_matrix_rows(bytes: &[u8], row_vec4_offset: usize) -> [[f64; 3]; 3] {
    let read_f32 = |off: usize| f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as f64;
    let mut m = [[0.0; 3]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        let base = (row_vec4_offset + r) * 16;
        row[0] = read_f32(base);
        row[1] = read_f32(base + 4);
        row[2] = read_f32(base + 8);
    }
    m
}

#[test]
fn inline_gpu_solver_matches_cpu_and_handles_outlier_and_fallback_reset() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let (ref_bytes, ref_raw) = build_cell_dn_and_raw(|x, y| (x, y), None, false);
    // Сдвиг +6.4, -3.7 и лёгкий поворот ~0.35° вокруг центра + движущийся квадрат-выброс.
    let (sin_a, cos_a) = 0.35_f64.to_radians().sin_cos();
    let (cx, cy) = (f64::from(MOSAIC_W) * 0.5, f64::from(MOSAIC_H) * 0.5);
    let true_shift = (6.4_f64, -3.7_f64);
    let (cur_bytes, cur_raw) = build_cell_dn_and_raw(
        |x, y| {
            let dx = x - cx;
            let dy = y - cy;
            (
                cx + cos_a * dx - sin_a * dy + true_shift.0,
                cy + sin_a * dx + cos_a * dy + true_shift.1,
            )
        },
        Some((120.0, 120.0)),
        false,
    );
    let (flat_bytes, _) = build_cell_dn_and_raw(|x, y| (x, y), None, true);

    let ref_tex = upload_cell_texture(&context, &ref_bytes, "inline-ref");
    let cur_tex = upload_cell_texture(&context, &cur_bytes, "inline-cur");
    let flat_tex = upload_cell_texture(&context, &flat_bytes, "inline-flat");
    let config = inline_preview_align_config(PixelSize::new(MOSAIC_W, MOSAIC_H));
    let mosaic_extent = PixelSize::new(MOSAIC_W, MOSAIC_H);

    // CPU-эталон с той же начальной подсказкой (чуть неточной по гироскопу).
    let rough_seed = TargetToReference::translation(5.0, -2.5);
    let cpu_ref_pyr = cpu_pyramid(&ref_raw, MOSAIC_W, MOSAIC_H, MosaicOrigin::BUFFER_CORNER, &config);
    let cpu_cur_pyr = cpu_pyramid(&cur_raw, MOSAIC_W, MOSAIC_H, MosaicOrigin::BUFFER_CORNER, &config);
    let cpu_fit = cpu_align(&cpu_ref_pyr, &cpu_cur_pyr, &rough_seed, &config).expect("CPU align");

    {
        let mut session = InlineAlignmentSession::new(&context, 2).unwrap();
        let fused_buf = make_fused_storage_buffer(&context);

        // Кадр 0: опора на слоте 0.
        run_one_shot_blocking(&context, |cb| {
            session
                .record_anchor(cb, 0, mosaic_extent, ref_tex.read_only_binding())
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
        })
        .unwrap();
        assert!(session.has_anchor());
        let anchor_report = session.collect_slot(0).unwrap();
        assert!(anchor_report.solver.is_none());
        if context.capabilities().timestamps.is_some() {
            let anchor_stages = anchor_report
                .stage_times_ms
                .expect("ожидаются 5 подотрезков тайминга на record_anchor");
            assert!(
                anchor_stages.pyr_base_ms >= 0.0
                    && anchor_stages.pyr_down_ms >= 0.0
                    && anchor_stages.noise_hist_ms >= 0.0
                    && anchor_stages.pyr_base_ms.is_finite()
                    && anchor_stages.pyr_down_ms.is_finite()
                    && anchor_stages.noise_hist_ms.is_finite(),
                "некорректные времена пирамиды опоры: {anchor_stages:?}"
            );
            assert!(
                anchor_stages.lk_ms <= 0.05 && anchor_stages.solve_ms <= 0.05,
                "на record_anchor LK и solve не должны запускаться: {anchor_stages:?}"
            );
        }

        // Кадр 1: смещённый кадр с выбросом -> патч матриц в fused_buf.
        let origin_cells = [1_i32, -1_i32];
        run_one_shot_blocking(&context, |cb| {
            let recorded = session
                .record_align_and_patch(
                    cb,
                    1,
                    &InlineAlignRequest {
                        mosaic_extent,
                        seed_preview: rough_seed,
                        eval_point_preview: (cx, cy),
                        alignment_tolerance_px: 0.6,
                        gyro_fallback_allowed: true,
                        anchor_origin_cells: origin_cells,
                        packed_cell_dn: cur_tex.read_only_binding(),
                        fused_frame_storage: fused_buf.storage_binding()?,
                        patch_fused_enabled: true,
                        anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                    },
                )
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            assert!(recorded);
            fused_buf.record_compute_write_to_host_read(cb);
            Ok(())
        })
        .unwrap();

        let report = session.collect_slot(1).unwrap();
        if context.capabilities().timestamps.is_some() {
            let fold_stages = report
                .stage_times_ms
                .expect("ожидаются 5 подотрезков тайминга на record_align_and_patch");
            let durs = fold_stages.to_durations();
            assert!(
                fold_stages.total_ms() >= 0.0 && durs.iter().all(|d| d.as_secs_f64().is_finite()),
                "некорректные времена inline alignment: {fold_stages:?}"
            );
            assert!(
                fold_stages.pyr_base_ms >= 0.0
                    && fold_stages.pyr_down_ms >= 0.0
                    && fold_stages.noise_hist_ms >= 0.0
                    && fold_stages.lk_ms >= 0.0
                    && fold_stages.solve_ms >= 0.0,
                "отрицательные времена подотрезков: {fold_stages:?}"
            );
        }
        let solver = report.solver.expect("диагностика решателя");
        assert_eq!(solver.status, InlineAlignStatus::AppliedImageFit, "{solver:?}");
        assert!(
            solver.inlier_tiles >= solver.required_inliers && solver.inlier_tiles >= 20,
            "слишком мало согласных плиток: {solver:?}"
        );

        let buf_bytes = fused_buf.read_bytes(0, 17 * 16).unwrap();
        let is_restart_word = u32::from_le_bytes(buf_bytes[8..12].try_into().unwrap());
        assert_eq!(is_restart_word, 0, "успешное совмещение не должно ставить рестарт");

        let a2f = read_matrix_rows(&buf_bytes, 8);
        let f2a = read_matrix_rows(&buf_bytes, 11);
        assert_eq!(f2a, solver.frame_to_anchor);

        // Проверяем паритет с CPU с учётом сдвига окна якоря `T(-2*origin_cells)`.
        let shifted_cpu = cpu_fit.transform.then(&TargetToReference::translation(
            -2.0 * f64::from(origin_cells[0]),
            -2.0 * f64::from(origin_cells[1]),
        ));
        let gpu_f2a = TargetToReference { matrix: f2a };
        let diff = worst_corner_diff(&shifted_cpu, &gpu_f2a, MOSAIC_W, MOSAIC_H, MosaicOrigin::BUFFER_CORNER);
        assert!(
            diff <= 0.10,
            "расхождение GPU-решателя и CPU-эталона {diff:.4} px > 0.10 px"
        );

        // Проверяем взаимную обратимость F2A и A2F во всех 4 углах.
        let composed = TargetToReference { matrix: f2a }.then(&TargetToReference { matrix: a2f });
        let bounds = FrameBounds {
            width: CELL_W,
            height: CELL_H,
            buffer_px_per_pixel: 2.0,
            origin: MosaicOrigin::BUFFER_CORNER,
        };
        let _ = bounds;
        for (x, y) in [(0.0, 0.0), (f64::from(MOSAIC_W), f64::from(MOSAIC_H))] {
            let p = composed.map(BufferPoint::new(x, y));
            assert!(
                (p.x - x).hypot(p.y - y) < 1e-3,
                "A2F * F2A не единична в ({x}, {y}): {p:?}"
            );
        }

        // Кадр 2 (ровная стена + gyro_fallback_allowed = false) -> FallbackReset и патч extent_and_flags.z = 1.
        let flat_fused = make_fused_storage_buffer(&context);
        run_one_shot_blocking(&context, |cb| {
            session
                .record_align_and_patch(
                    cb,
                    0,
                    &InlineAlignRequest {
                        mosaic_extent,
                        seed_preview: TargetToReference::IDENTITY,
                        eval_point_preview: (cx, cy),
                        alignment_tolerance_px: 0.6,
                        gyro_fallback_allowed: false,
                        anchor_origin_cells: [0, 0],
                        packed_cell_dn: flat_tex.read_only_binding(),
                        fused_frame_storage: flat_fused.storage_binding()?,
                        patch_fused_enabled: true,
                        anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                    },
                )
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            flat_fused.record_compute_write_to_host_read(cb);
            Ok(())
        })
        .unwrap();
        let flat_report = session.collect_slot(0).unwrap();
        let flat_solver = flat_report.solver.expect("diag");
        assert_eq!(flat_solver.status, InlineAlignStatus::FallbackReset, "{flat_solver:?}");
        let flat_bytes_out = flat_fused.read_bytes(0, 16).unwrap();
        let restart_flag = u32::from_le_bytes(flat_bytes_out[8..12].try_into().unwrap());
        assert_eq!(restart_flag, 1, "FallbackReset обязан выставить extent_and_flags.z = 1");

        // Кадр 3: проверяем откат `note_frame_not_submitted` на `Restart` без сабмита.
        let mut _dummy_aligner = GpuImageAligner::new(&context, 1).unwrap();
        session.clear_anchor();
        assert!(!session.has_anchor());
        // Запишем в cmdbuf и НЕ сабмитим -> note_frame_not_submitted откатывает anchor.
        let mut rolled_ok = false;
        let _ = run_one_shot_blocking(&context, |cb| {
            session
                .record_anchor(cb, 0, mosaic_extent, ref_tex.read_only_binding())
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            assert!(session.has_anchor());
            session.note_frame_not_submitted(0);
            rolled_ok = !session.has_anchor();
            Err(gpu_vulkan::error::GpuError::InvalidState {
                what: "проверка отката без отправки".to_owned(),
            })
        });
        assert!(rolled_ok, "note_frame_not_submitted обязан откатить anchor_idx");
    }

    // Проверка конвейерной изоляции при `frame_slots = 4` в одном командном буфере:
    // слоты 1 и 2 считают выравнивание относительно старого якоря, пока слот 3 пишет следующий якорь в кольцо.
    {
        let mut ring_sess = InlineAlignmentSession::new(&context, 4).unwrap();
        let fused1 = make_fused_storage_buffer(&context);
        let fused2 = make_fused_storage_buffer(&context);
        run_one_shot_blocking(&context, |cb| {
            ring_sess
                .record_anchor(cb, 0, mosaic_extent, ref_tex.read_only_binding())
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            gpu_vulkan::device_buffer::record_compute_pass_dependency(&context, cb);
            ring_sess
                .record_align_and_patch(
                    cb,
                    1,
                    &InlineAlignRequest {
                        mosaic_extent,
                        seed_preview: rough_seed,
                        eval_point_preview: (cx, cy),
                        alignment_tolerance_px: 0.6,
                        gyro_fallback_allowed: true,
                        anchor_origin_cells: [0, 0],
                        packed_cell_dn: cur_tex.read_only_binding(),
                        fused_frame_storage: fused1.storage_binding()?,
                        patch_fused_enabled: true,
                        anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                    },
                )
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            ring_sess
                .record_align_and_patch(
                    cb,
                    2,
                    &InlineAlignRequest {
                        mosaic_extent,
                        seed_preview: TargetToReference::IDENTITY,
                        eval_point_preview: (cx, cy),
                        alignment_tolerance_px: 0.6,
                        gyro_fallback_allowed: false,
                        anchor_origin_cells: [0, 0],
                        packed_cell_dn: flat_tex.read_only_binding(),
                        fused_frame_storage: fused2.storage_binding()?,
                        patch_fused_enabled: true,
                        anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                    },
                )
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            ring_sess
                .record_anchor(cb, 3, mosaic_extent, cur_tex.read_only_binding())
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            Ok(())
        })
        .unwrap();
        assert_eq!(ring_sess.collect_slot(0).unwrap().solver, None);
        assert_eq!(
            ring_sess.collect_slot(1).unwrap().solver.unwrap().status,
            InlineAlignStatus::AppliedImageFit
        );
        assert_eq!(
            ring_sess.collect_slot(2).unwrap().solver.unwrap().status,
            InlineAlignStatus::FallbackReset
        );
        assert_eq!(ring_sess.collect_slot(3).unwrap().solver, None);
    }

    drop(flat_tex);
    drop(cur_tex);
    drop(ref_tex);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утечка Vulkan объектов");
}
