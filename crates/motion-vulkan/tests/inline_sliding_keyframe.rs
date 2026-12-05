//! Инвариантные GPU-тесты автономного скользящего ключевого кадра, 2-DOF фолбэка,
//! мягкой перевязки (`SoftRebase`) и защиты от 3-слотовой гонки в `InlineAlignmentSession`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use std::f64::consts::PI;

use camera_contract::geometry::PixelSize;
use camera_motion::TargetToReference;
use camera_motion::image_align::MosaicOrigin;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::sampled_texture::{SampledTexture, TextureDesc, TextureFormat};
use motion_vulkan::{
    InlineAlignModel, InlineAlignRequest, InlineAlignStatus, InlineAlignmentSession, InlineAnchorMode,
};
use support::{assert_no_validation_errors, gpu_context_or_skip, worst_corner_diff};

const MOSAIC_W: u32 = 1024;
const MOSAIC_H: u32 = 768;
const CELL_W: u32 = MOSAIC_W / 2;
const CELL_H: u32 = MOSAIC_H / 2;

fn f32_to_f16_bits(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x7f_ffff;
    if exp == 255 {
        return sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let exp16 = exp - 127 + 15;
    if exp16 >= 31 {
        return sign | 0x7c00;
    }
    if exp16 <= 0 {
        return sign;
    }
    sign | ((exp16 as u16) << 10) | ((mant >> 13) as u16)
}

fn scene_dn(x: f64, y: f64) -> f64 {
    // Многомасштабная сцена без мёртвого алиасинга на L3/L4 (16–32 px/пиксель).
    let base = 360.0
        + 130.0 * (x / 79.0).sin() * (y / 67.0).cos()
        + 95.0 * (x / 37.0 + y / 43.0).sin()
        + 65.0 * (x / 17.0 - y / 19.0).cos()
        + 35.0 * (x / 6.3 + y / 7.9).sin();
    base.clamp(10.0, 950.0)
}

fn build_cell_dn(warp: impl Fn(f64, f64) -> (f64, f64), single_band_y: Option<(f64, f64)>, flat: bool) -> Vec<u8> {
    let mut cell_bytes = Vec::with_capacity((CELL_W * CELL_H * 8) as usize);
    for cy in 0..CELL_H {
        for cx in 0..CELL_W {
            for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                let x = f64::from(cx * 2) + dx + 0.5;
                let y = f64::from(cy * 2) + dy + 0.5;
                let v = if flat {
                    200.0
                } else {
                    let (wx, wy) = warp(x, y);
                    if let Some((y0, y1)) = single_band_y
                        && !(y0..y1).contains(&wy)
                    {
                        200.0
                    } else {
                        scene_dn(wx, wy)
                    }
                };
                cell_bytes.extend_from_slice(&f32_to_f16_bits(v as f32).to_le_bytes());
            }
        }
    }
    cell_bytes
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
    let mut initial = [0_u8; 17 * 16];
    let write_vec4 = |dst: &mut [u8], idx: usize, v: [f32; 4]| {
        let base = idx * 16;
        for (c, val) in v.iter().enumerate() {
            dst[base + c * 4..base + c * 4 + 4].copy_from_slice(&val.to_le_bytes());
        }
    };
    write_vec4(&mut initial, 3, [0.0, 0.0, 1.0, 1.0]);
    write_vec4(&mut initial, 8, [1.0, 0.0, 0.0, 0.0]);
    write_vec4(&mut initial, 9, [0.0, 1.0, 0.0, 0.0]);
    write_vec4(&mut initial, 10, [0.0, 0.0, 1.0, 0.0]);
    write_vec4(&mut initial, 11, [1.0, 0.0, 0.0, 0.0]);
    write_vec4(&mut initial, 12, [0.0, 1.0, 0.0, 0.0]);
    write_vec4(&mut initial, 13, [0.0, 0.0, 1.0, 0.0]);
    buf.write_bytes(0, &initial).unwrap();
    buf
}

fn read_f32_at(bytes: &[u8], byte_offset: usize) -> f32 {
    f32::from_le_bytes(bytes[byte_offset..byte_offset + 4].try_into().unwrap())
}

fn read_u32_at(bytes: &[u8], byte_offset: usize) -> u32 {
    u32::from_le_bytes(bytes[byte_offset..byte_offset + 4].try_into().unwrap())
}

#[test]
fn inline_gpu_translation_fallback_recovers_single_band_shift() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mosaic_extent = PixelSize::new(MOSAIC_W, MOSAIC_H);
    let eval_pt = (f64::from(MOSAIC_W) * 0.5, f64::from(MOSAIC_H) * 0.5);
    let true_shift = (5.2, -2.4);

    let ref_tex = upload_cell_texture(
        &context,
        &build_cell_dn(|x, y| (x, y), Some((192.0, 384.0)), false),
        "trans-ref",
    );
    let cur_tex = upload_cell_texture(
        &context,
        &build_cell_dn(|x, y| (x + true_shift.0, y + true_shift.1), Some((192.0, 384.0)), false),
        "trans-cur",
    );
    let fused = make_fused_storage_buffer(&context);
    let mut session = InlineAlignmentSession::new(&context, 2).unwrap();

    run_one_shot_blocking(&context, |cb| {
        session
            .record_anchor_with_exposure(cb, 0, mosaic_extent, ref_tex.read_only_binding(), 1.0)
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        session
            .record_align_and_patch(
                cb,
                1,
                &InlineAlignRequest {
                    mosaic_extent,
                    seed_preview: TargetToReference::translation(4.6, -1.9),
                    eval_point_preview: eval_pt,
                    alignment_tolerance_px: 0.6,
                    gyro_fallback_allowed: false,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: cur_tex.read_only_binding(),
                    fused_frame_storage: fused.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        Ok(())
    })
    .unwrap();

    let _ = session.collect_slot(0).unwrap();
    let solver = session.collect_slot(1).unwrap().solver.expect("diag");
    assert_eq!(solver.status, InlineAlignStatus::AppliedImageFit, "{solver:?}");
    assert_eq!(solver.model, InlineAlignModel::Translation, "{solver:?}");
    let gpu_f2a = TargetToReference {
        matrix: solver.frame_to_anchor,
    };
    let expected = TargetToReference::translation(true_shift.0, true_shift.1);
    let diff = worst_corner_diff(&gpu_f2a, &expected, MOSAIC_W, MOSAIC_H, MosaicOrigin::BUFFER_CORNER);
    assert!(
        diff <= 0.40,
        "ошибка 2-DOF GPU Translation {diff:.4} px > 0.40 px (0.1 пикс L2)"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn inline_gpu_sliding_keyframe_tracks_over_400px_pan_and_soft_rebases_with_exposure() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mosaic_extent = PixelSize::new(MOSAIC_W, MOSAIC_H);
    let eval_pt = (f64::from(MOSAIC_W) * 0.5, f64::from(MOSAIC_H) * 0.5);

    let mut session = InlineAlignmentSession::new(&context, 3).unwrap();
    let anchor_tex = upload_cell_texture(&context, &build_cell_dn(|x, y| (x, y), None, false), "slide-0");

    run_one_shot_blocking(&context, |cb| {
        session
            .record_anchor_with_exposure(cb, 0, mosaic_extent, anchor_tex.read_only_binding(), 1.0)
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
    })
    .unwrap();
    let _ = session.collect_slot(0).unwrap();

    // 5 последовательных шагов панорамирования по (85, 15) px/кадр -> суммарный сдвиг 425 px по X > 400 px.
    let step_dx = 85.0_f64;
    let step_dy = 15.0_f64;
    let mut prev_pos = (0.0_f64, 0.0_f64);
    for step in 1_u32..=5 {
        let cur_pos = (f64::from(step) * step_dx, f64::from(step) * step_dy);
        let tex = upload_cell_texture(
            &context,
            &build_cell_dn(|x, y| (x + cur_pos.0, y + cur_pos.1), None, false),
            "slide-pan",
        );
        let fused = make_fused_storage_buffer(&context);
        let slot = (step as usize) % 3;
        run_one_shot_blocking(&context, |cb| {
            session
                .record_align_and_patch(
                    cb,
                    slot,
                    &InlineAlignRequest {
                        mosaic_extent,
                        seed_preview: TargetToReference::translation(step_dx - 1.2, step_dy + 0.8),
                        eval_point_preview: eval_pt,
                        alignment_tolerance_px: 0.8,
                        gyro_fallback_allowed: false,
                        anchor_origin_cells: [0, 0],
                        packed_cell_dn: tex.read_only_binding(),
                        fused_frame_storage: fused.storage_binding()?,
                        patch_fused_enabled: true,
                        anchor_mode: InlineAnchorMode::GpuSlidingKeyframe {
                            promote_kf_candidate: true,
                            rebase_corner_drift_px: 120.0,
                            cur_exposure_product: 2.0,
                        },
                    },
                )
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            fused.record_compute_write_to_host_read(cb);
            Ok(())
        })
        .unwrap();

        let solver = session.collect_slot(slot).unwrap().solver.expect("diag");
        assert_eq!(
            solver.status,
            InlineAlignStatus::AppliedImageFit,
            "step {step}: {solver:?}"
        );
        assert!(solver.did_promote_kf, "step {step} обязан повысить ключевой кадр");
        let gpu_state = session.anchor_gpu_state_blocking().unwrap();
        assert_eq!(gpu_state.origin_and_valid[2], 1, "step {step}: anchor остался валидным");
        prev_pos = cur_pos;
    }

    // Шаг 6: добавляем поворот на 5.0° вокруг центра -> углы сдвигаются > 55 px > rebase_corner_drift_px (40 px).
    let angle = 5.0_f64 * PI / 180.0;
    let (sin_a, cos_a) = angle.sin_cos();
    let cx = eval_pt.0;
    let cy = eval_pt.1;
    let rot_tex = upload_cell_texture(
        &context,
        &build_cell_dn(
            |x, y| {
                let dx = x - cx;
                let dy = y - cy;
                (
                    prev_pos.0 + cx + cos_a * dx - sin_a * dy,
                    prev_pos.1 + cy + sin_a * dx + cos_a * dy,
                )
            },
            None,
            false,
        ),
        "slide-rot",
    );
    let seed_rot = TargetToReference {
        matrix: [
            [cos_a, -sin_a, cx - cos_a * cx + sin_a * cy],
            [sin_a, cos_a, cy - sin_a * cx - cos_a * cy],
            [0.0, 0.0, 1.0],
        ],
    };
    let fused_rebase = make_fused_storage_buffer(&context);
    run_one_shot_blocking(&context, |cb| {
        session
            .record_align_and_patch(
                cb,
                0,
                &InlineAlignRequest {
                    mosaic_extent,
                    seed_preview: seed_rot,
                    eval_point_preview: eval_pt,
                    alignment_tolerance_px: 0.8,
                    gyro_fallback_allowed: false,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: rot_tex.read_only_binding(),
                    fused_frame_storage: fused_rebase.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::GpuSlidingKeyframe {
                        promote_kf_candidate: true,
                        rebase_corner_drift_px: 40.0,
                        cur_exposure_product: 2.0,
                    },
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        fused_rebase.record_compute_write_to_host_read(cb);
        Ok(())
    })
    .unwrap();

    let rot_solver = session.collect_slot(0).unwrap().solver.expect("rot diag");
    assert_eq!(rot_solver.status, InlineAlignStatus::AppliedImageFit, "{rot_solver:?}");
    assert!(
        rot_solver.did_soft_rebase,
        "ожидался SoftRebase при крене 5°: {rot_solver:?}"
    );
    assert!(rot_solver.did_promote_kf);

    let bytes = fused_rebase.read_bytes(0, 17 * 16).unwrap();
    assert_eq!(
        read_u32_at(&bytes, 8),
        2,
        "SoftRebase обязан выставить extent_and_flags.z = 2"
    );
    let ratio = read_f32_at(&bytes, 3 * 16 + 8);
    assert!(
        (ratio - 2.0).abs() < 1e-4,
        "ожидался exposure ratio 2.0, получено {ratio}"
    );

    let state = session.anchor_gpu_state_blocking().unwrap();
    assert_eq!(state.origin_and_valid[0..3], [0, 0, 1]);
    assert!((state.exposure_and_pad[0] - 2.0).abs() < 1e-4);
    assert_no_validation_errors(&context);
}

#[test]
fn inline_gpu_three_slot_fallback_reset_poisons_in_flight_slots() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mosaic_extent = PixelSize::new(MOSAIC_W, MOSAIC_H);
    let eval_pt = (f64::from(MOSAIC_W) * 0.5, f64::from(MOSAIC_H) * 0.5);

    let ref_tex = upload_cell_texture(&context, &build_cell_dn(|x, y| (x, y), None, false), "race-ref");
    let flat_tex = upload_cell_texture(&context, &build_cell_dn(|x, y| (x, y), None, true), "race-flat");
    let cur_tex = upload_cell_texture(
        &context,
        &build_cell_dn(|x, y| (x + 4.0, y - 2.0), None, false),
        "race-cur",
    );
    let fused1 = make_fused_storage_buffer(&context);
    let fused2 = make_fused_storage_buffer(&context);

    let mut session = InlineAlignmentSession::new(&context, 3).unwrap();
    run_one_shot_blocking(&context, |cb| {
        session
            .record_anchor_with_exposure(cb, 0, mosaic_extent, ref_tex.read_only_binding(), 1.0)
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        session
            .record_align_and_patch(
                cb,
                1,
                &InlineAlignRequest {
                    mosaic_extent,
                    seed_preview: TargetToReference::IDENTITY,
                    eval_point_preview: eval_pt,
                    alignment_tolerance_px: 0.6,
                    gyro_fallback_allowed: false,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: flat_tex.read_only_binding(),
                    fused_frame_storage: fused1.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::GpuSlidingKeyframe {
                        promote_kf_candidate: true,
                        rebase_corner_drift_px: 64.0,
                        cur_exposure_product: 1.0,
                    },
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        session
            .record_align_and_patch(
                cb,
                2,
                &InlineAlignRequest {
                    mosaic_extent,
                    seed_preview: TargetToReference::translation(4.0, -2.0),
                    eval_point_preview: eval_pt,
                    alignment_tolerance_px: 0.6,
                    gyro_fallback_allowed: true,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: cur_tex.read_only_binding(),
                    fused_frame_storage: fused2.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::GpuSlidingKeyframe {
                        promote_kf_candidate: false,
                        rebase_corner_drift_px: 64.0,
                        cur_exposure_product: 1.0,
                    },
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        fused1.record_compute_write_to_host_read(cb);
        fused2.record_compute_write_to_host_read(cb);
        Ok(())
    })
    .unwrap();

    let _ = session.collect_slot(0).unwrap();
    let s1 = session.collect_slot(1).unwrap().solver.expect("slot1 diag");
    let s2 = session.collect_slot(2).unwrap().solver.expect("slot2 diag");
    assert_eq!(s1.status, InlineAlignStatus::FallbackReset);
    assert_eq!(
        s2.status,
        InlineAlignStatus::FallbackReset,
        "slot2 обязан увидеть valid=0 после слота 1"
    );

    let b1 = fused1.read_bytes(0, 16).unwrap();
    let b2 = fused2.read_bytes(0, 16).unwrap();
    assert_eq!(read_u32_at(&b1, 8), 1, "slot1 Restart=1");
    assert_eq!(read_u32_at(&b2, 8), 1, "slot2 Restart=1 без перемешивания памяти");
    assert_eq!(session.anchor_gpu_state_blocking().unwrap().origin_and_valid[2], 0);
    assert_no_validation_errors(&context);
}

#[test]
fn inline_gpu_note_frame_not_submitted_rolls_back_promoted_keyframe() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mosaic_extent = PixelSize::new(MOSAIC_W, MOSAIC_H);
    let eval_pt = (f64::from(MOSAIC_W) * 0.5, f64::from(MOSAIC_H) * 0.5);

    let ref_tex = upload_cell_texture(&context, &build_cell_dn(|x, y| (x, y), None, false), "rb-ref");
    let cur_tex = upload_cell_texture(
        &context,
        &build_cell_dn(|x, y| (x + 6.4, y - 3.2), None, false),
        "rb-cur",
    );
    let fused_dropped = make_fused_storage_buffer(&context);
    let fused_real = make_fused_storage_buffer(&context);

    let mut session = InlineAlignmentSession::new(&context, 3).unwrap();
    run_one_shot_blocking(&context, |cb| {
        session
            .record_anchor_with_exposure(cb, 0, mosaic_extent, ref_tex.read_only_binding(), 1.0)
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
    })
    .unwrap();
    let _ = session.collect_slot(0).unwrap();

    // Записываем promotion в слот 1, но НЕ отправляем его на GPU.
    let mut rolled_back = false;
    let _ = run_one_shot_blocking(&context, |cb| {
        session
            .record_align_and_patch(
                cb,
                1,
                &InlineAlignRequest {
                    mosaic_extent,
                    seed_preview: TargetToReference::translation(6.0, -3.0),
                    eval_point_preview: eval_pt,
                    alignment_tolerance_px: 0.6,
                    gyro_fallback_allowed: false,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: cur_tex.read_only_binding(),
                    fused_frame_storage: fused_dropped.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::GpuSlidingKeyframe {
                        promote_kf_candidate: true,
                        rebase_corner_drift_px: 64.0,
                        cur_exposure_product: 1.0,
                    },
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        session.note_frame_not_submitted(1);
        rolled_back = session.has_anchor();
        Err(gpu_vulkan::error::GpuError::InvalidState {
            what: "прерывание сабмита".to_owned(),
        })
    });
    assert!(rolled_back);

    // Реальный сабмит после отката должен по-прежнему выравниваться относительно `ref_tex` и находить `(6.4, -3.2)`.
    run_one_shot_blocking(&context, |cb| {
        session
            .record_align_and_patch(
                cb,
                1,
                &InlineAlignRequest {
                    mosaic_extent,
                    seed_preview: TargetToReference::translation(5.8, -2.7),
                    eval_point_preview: eval_pt,
                    alignment_tolerance_px: 0.6,
                    gyro_fallback_allowed: false,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: cur_tex.read_only_binding(),
                    fused_frame_storage: fused_real.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::GpuSlidingKeyframe {
                        promote_kf_candidate: false,
                        rebase_corner_drift_px: 64.0,
                        cur_exposure_product: 1.0,
                    },
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        Ok(())
    })
    .unwrap();
    let solver = session.collect_slot(1).unwrap().solver.expect("diag");
    assert_eq!(solver.status, InlineAlignStatus::AppliedImageFit, "{solver:?}");
    let gpu_f2a = TargetToReference {
        matrix: solver.frame_to_anchor,
    };
    let expected = TargetToReference::translation(6.4, -3.2);
    let diff = worst_corner_diff(&gpu_f2a, &expected, MOSAIC_W, MOSAIC_H, MosaicOrigin::BUFFER_CORNER);
    assert!(diff <= 0.25, "после отката опора сломалась, ошибка {diff:.4} px");
    assert_no_validation_errors(&context);
}
