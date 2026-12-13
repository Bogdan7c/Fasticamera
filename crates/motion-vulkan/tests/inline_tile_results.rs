//! Результат каждой плитки Лукаса–Канаде встроенного совмещения «как есть» (flight-recorder 04, FR33) на реальном GPU
//! (RADV, validation).
//!
//! Что доказываем (результат, а не вызов):
//! 1. **По просьбе.** Запись с просьбой отдаёт плитки (сетка 6×4, статус и сдвиг каждой) и они согласуются с итогом
//!    решателя; та же сцена без просьбы — ничего. Буферы копии выделяет только взвод слоя (`prepare_tile_results`), не
//!    запись кадра, и в память совмещения (`memory_bytes`) не входят.
//! 2. **Одноразовость.** Просьба действует на ОДНУ запись слота: следующая запись без новой просьбы не отдаёт чужих
//!    (устаревших) плиток, хотя буфер уже выделен.
//! 3. **Нет копии там, где нечего копировать.** Кадр-опора, откат отправки и слот вне кольца не дают плиток.
//! 4. **Журнал не ломает совмещение (E10).** Просьба без подготовленных буферов даёт отказ копии, но кадр совмещён так
//!    же, как без просьбы.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use camera_contract::geometry::PixelSize;
use camera_motion::TargetToReference;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::sampled_texture::{SampledTexture, TextureDesc, TextureFormat};
use motion_vulkan::{
    InlineAlignRequest, InlineAlignStatus, InlineAlignmentSession, InlineAnchorMode, InlineTileResults,
    InlineTileStatus, MotionVulkanError,
};
use support::{assert_no_validation_errors, gpu_context_or_skip};

const MOSAIC_W: u32 = 1024;
const MOSAIC_H: u32 = 768;
const CELL_W: u32 = MOSAIC_W / 2;
const CELL_H: u32 = MOSAIC_H / 2;
/// Полоса текстуры по высоте мозаики: вторая строка плиток сетки 6×4 (высота плитки 192).
const BAND: (f64, f64) = (192.0, 384.0);
const TRUE_SHIFT: (f64, f64) = (5.2, -2.4);
/// Предсказание гироскопа, с которого стартует спуск (чуть мимо истины).
const SEED_SHIFT: (f64, f64) = (4.6, -1.9);

fn f32_to_f16_bits(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x7f_ffff;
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
    let base = 360.0
        + 130.0 * (x / 79.0).sin() * (y / 67.0).cos()
        + 95.0 * (x / 37.0 + y / 43.0).sin()
        + 65.0 * (x / 17.0 - y / 19.0).cos()
        + 35.0 * (x / 6.3 + y / 7.9).sin();
    base.clamp(10.0, 950.0)
}

/// Кадр ячеек `RGBA16F`: сцена со сдвигом `shift`, текстура только в полосе `BAND` (вне неё плоский серый).
fn cell_frame(shift: (f64, f64), textured: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((CELL_W * CELL_H * 8) as usize);
    for cy in 0..CELL_H {
        for cx in 0..CELL_W {
            for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                let x = f64::from(cx * 2) + dx + 0.5;
                let y = f64::from(cy * 2) + dy + 0.5;
                let (wx, wy) = (x + shift.0, y + shift.1);
                let value = if textured && (BAND.0..BAND.1).contains(&wy) {
                    scene_dn(wx, wy)
                } else {
                    200.0
                };
                bytes.extend_from_slice(&f32_to_f16_bits(value as f32).to_le_bytes());
            }
        }
    }
    bytes
}

fn upload(context: &GpuContext, bytes: &[u8], label: &'static str) -> SampledTexture {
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

/// `FusedFrame`-образный буфер с единичными матрицами (решатель его патчит; тесту он нужен только как приёмник).
fn fused_buffer(context: &GpuContext) -> HostBuffer {
    let mut buffer = HostBuffer::new(context, 17 * 16, HostBufferUsage::UniformAndStorage).unwrap();
    let mut initial = [0_u8; 17 * 16];
    let mut put = |index: usize, values: [f32; 4]| {
        for (component, value) in values.iter().enumerate() {
            initial[index * 16 + component * 4..index * 16 + component * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
    };
    put(3, [0.0, 0.0, 1.0, 1.0]);
    for (index, row) in [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]
        .iter()
        .enumerate()
    {
        put(8 + index, *row);
        put(11 + index, *row);
    }
    buffer.write_bytes(0, &initial).unwrap();
    buffer
}

fn gpu_error(error: impl std::fmt::Display) -> GpuError {
    GpuError::InvalidState {
        what: error.to_string(),
    }
}

/// Стенд: сессия на 2 слота и опора (кадр с текстурой в полосе), записанная в слот 0.
struct Rig {
    context: GpuContext,
    session: InlineAlignmentSession,
    fused: HostBuffer,
}

impl Rig {
    fn new(context: &GpuContext) -> Self {
        let mut session = InlineAlignmentSession::new(context, 2).unwrap();
        let anchor = upload(context, &cell_frame((0.0, 0.0), true), "tiles-anchor");
        run_one_shot_blocking(context, |cb| {
            session
                .record_anchor_with_exposure(
                    cb,
                    0,
                    PixelSize::new(MOSAIC_W, MOSAIC_H),
                    anchor.read_only_binding(),
                    1.0,
                )
                .map_err(gpu_error)
        })
        .unwrap();
        session.collect_slot(0).unwrap();
        Self {
            context: context.clone(),
            session,
            fused: fused_buffer(context),
        }
    }

    /// Запись совмещения кадра `frame` в слот `slot`; возвращает итог решателя после fence.
    fn align(&mut self, slot: usize, frame: &SampledTexture) -> motion_vulkan::InlineAlignDiagnostics {
        let (session, fused) = (&mut self.session, &self.fused);
        run_one_shot_blocking(&self.context, |cb| {
            session
                .record_align_and_patch(
                    cb,
                    slot,
                    &InlineAlignRequest {
                        mosaic_extent: PixelSize::new(MOSAIC_W, MOSAIC_H),
                        seed_preview: TargetToReference::translation(SEED_SHIFT.0, SEED_SHIFT.1),
                        eval_point_preview: (f64::from(MOSAIC_W) * 0.5, f64::from(MOSAIC_H) * 0.5),
                        alignment_tolerance_px: 0.6,
                        gyro_fallback_allowed: false,
                        anchor_origin_cells: [0, 0],
                        packed_cell_dn: frame.read_only_binding(),
                        fused_frame_storage: fused.storage_binding()?,
                        patch_fused_enabled: true,
                        anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                    },
                )
                .map_err(gpu_error)?;
            Ok(())
        })
        .unwrap();
        self.session.collect_slot(slot).unwrap().solver.expect("итог решателя")
    }
}

fn status_counts(results: &InlineTileResults) -> (usize, usize) {
    let converged = results
        .tiles()
        .iter()
        .filter(|tile| tile.status == InlineTileStatus::Converged)
        .count();
    let no_texture = results
        .tiles()
        .iter()
        .filter(|tile| {
            matches!(
                tile.status,
                InlineTileStatus::NoTextureTarget | InlineTileStatus::NoTextureReference
            )
        })
        .count();
    (converged, no_texture)
}

#[test]
fn a_requested_frame_returns_every_tile_and_they_agree_with_the_solver_while_an_unrequested_one_returns_nothing() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context);
    let frame = upload(&context, &cell_frame(TRUE_SHIFT, true), "tiles-frame");

    // Без просьбы: плиток нет и буфер копии не выделен.
    let plain = rig.align(1, &frame);
    let memory_after_first_plain = rig.session.memory_bytes();
    rig.align(1, &frame);
    assert_eq!(plain.status, InlineAlignStatus::AppliedImageFit);
    assert!(
        rig.session.take_tile_results(1).unwrap().is_none(),
        "не просили — плиток нет"
    );
    assert_eq!(rig.session.memory_bytes(), memory_after_first_plain);
    assert_eq!(
        rig.session.tile_copy_memory_bytes(),
        0,
        "слой не взводили — буферов копии нет"
    );

    // Взвод слоя выделяет буферы копии всех слотов (2 × 64 плитки × 32 байта), а память совмещения не меняется (E10).
    rig.session.prepare_tile_results().unwrap();
    assert_eq!(rig.session.tile_copy_memory_bytes(), 2 * 64 * 32);
    assert_eq!(
        rig.session.memory_bytes(),
        memory_after_first_plain,
        "буферы журнала не входят в память совмещения"
    );
    rig.session.prepare_tile_results().unwrap();
    assert_eq!(
        rig.session.tile_copy_memory_bytes(),
        2 * 64 * 32,
        "повторный взвод ничего не добавляет"
    );

    // С просьбой: сетка 6×4, плитки полосы сошлись со сдвигом сцены, остальные — «нет текстуры».
    rig.session.request_tile_results(1).unwrap();
    let requested = rig.align(1, &frame);
    let tiles = rig
        .session
        .take_tile_results(1)
        .unwrap()
        .expect("просили — плитки есть");
    assert_eq!(tiles.grid(), (6, 4));
    assert_eq!(tiles.tiles().len(), 24);
    let (converged, no_texture) = status_counts(&tiles);
    // Текстурна только вторая строка плиток (6 штук): она сходится, остальные 18 — без текстуры.
    assert_eq!(converged, 6, "{:?}", tiles.tiles());
    assert_eq!(no_texture, 18, "{:?}", tiles.tiles());
    for (index, tile) in tiles.tiles().iter().enumerate() {
        let row = index / 6;
        if row == 1 {
            assert_eq!(tile.status, InlineTileStatus::Converged, "плитка {index}");
            // Сдвиг плитки — добавка к предсказанию: истинный сдвиг сцены минус seed, и ровно то, что сложил решатель.
            let expected_vs_truth = (TRUE_SHIFT.0 - SEED_SHIFT.0, TRUE_SHIFT.1 - SEED_SHIFT.1);
            let expected_vs_solver = (
                requested.frame_to_anchor[0][2] - SEED_SHIFT.0,
                requested.frame_to_anchor[1][2] - SEED_SHIFT.1,
            );
            let offset = (f64::from(tile.offset_px[0]), f64::from(tile.offset_px[1]));
            assert!(
                (offset.0 - expected_vs_truth.0).abs() < 0.5 && (offset.1 - expected_vs_truth.1).abs() < 0.5,
                "плитка {index}: добавка {offset:?} против истины {expected_vs_truth:?}"
            );
            assert!(
                (offset.0 - expected_vs_solver.0).abs() < 0.35 && (offset.1 - expected_vs_solver.1).abs() < 0.35,
                "плитка {index}: добавка {offset:?} против итога решателя {expected_vs_solver:?}"
            );
            assert!(
                tile.gain > 0.5 && tile.gain < 2.0,
                "плитка {index}: усиление {}",
                tile.gain
            );
        } else {
            assert!(
                matches!(
                    tile.status,
                    InlineTileStatus::NoTextureTarget | InlineTileStatus::NoTextureReference
                ),
                "плитка {index}: {:?}",
                tile.status
            );
        }
    }
    assert_eq!(
        converged as u32, requested.usable_tiles,
        "сошедшихся плиток столько, сколько решатель счёл пригодными"
    );
    // Запись с просьбой ничего не выделила: буферы были готовы заранее.
    assert_eq!(rig.session.tile_copy_memory_bytes(), 2 * 64 * 32);
    assert_eq!(rig.session.memory_bytes(), memory_after_first_plain);
    assert_no_validation_errors(&context);
}

#[test]
fn the_request_serves_one_recording_only_and_a_later_frame_never_shows_stale_tiles() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context);
    rig.session.prepare_tile_results().unwrap();
    let textured = upload(&context, &cell_frame(TRUE_SHIFT, true), "tiles-textured");
    let flat = upload(&context, &cell_frame((0.0, 0.0), false), "tiles-flat");
    rig.session.request_tile_results(1).unwrap();
    rig.align(1, &textured);
    assert!(rig.session.take_tile_results(1).unwrap().is_some());
    assert!(
        rig.session.take_tile_results(1).unwrap().is_none(),
        "плитки отдаются один раз"
    );
    // Тот же слот, без новой просьбы, другая сцена: буфер копии ещё хранит старые плитки, но они не выдаются.
    rig.align(1, &flat);
    assert!(
        rig.session.take_tile_results(1).unwrap().is_none(),
        "просьба не пережила запись"
    );
    // Новая просьба на плоской сцене: плитки есть и они — НОВЫЕ (ни одной сошедшейся: текстуры нет).
    rig.session.request_tile_results(1).unwrap();
    rig.align(1, &flat);
    let tiles = rig.session.take_tile_results(1).unwrap().expect("просили");
    assert_eq!(
        status_counts(&tiles).0,
        0,
        "сцена плоская: сошедшихся плиток нет, а не остатки прошлой"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn anchor_frames_rollbacks_and_missing_slots_give_no_tiles() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context);
    rig.session.prepare_tile_results().unwrap();
    let frame = upload(&context, &cell_frame(TRUE_SHIFT, true), "tiles-frame");
    // Просьба и кадр-опора на слоте: плиток нет, просьба снята (следующее совмещение копии не делает).
    rig.session.request_tile_results(0).unwrap();
    let anchor = upload(&context, &cell_frame((0.0, 0.0), true), "tiles-anchor-2");
    run_one_shot_blocking(&context, |cb| {
        rig.session
            .record_anchor_with_exposure(
                cb,
                0,
                PixelSize::new(MOSAIC_W, MOSAIC_H),
                anchor.read_only_binding(),
                1.0,
            )
            .map_err(gpu_error)
    })
    .unwrap();
    rig.session.collect_slot(0).unwrap();
    assert!(
        rig.session.take_tile_results(0).unwrap().is_none(),
        "кадр-опора плиток не считает"
    );
    rig.align(0, &frame);
    assert!(
        rig.session.take_tile_results(0).unwrap().is_none(),
        "просьба кадра-опоры не пережила его"
    );
    // Откат отправки: записали с просьбой, но кадр не ушёл — плиток нет.
    rig.session.request_tile_results(1).unwrap();
    let (session, fused) = (&mut rig.session, &rig.fused);
    run_one_shot_blocking(&context, |cb| {
        session
            .record_align_and_patch(
                cb,
                1,
                &InlineAlignRequest {
                    mosaic_extent: PixelSize::new(MOSAIC_W, MOSAIC_H),
                    seed_preview: TargetToReference::translation(SEED_SHIFT.0, SEED_SHIFT.1),
                    eval_point_preview: (512.0, 384.0),
                    alignment_tolerance_px: 0.6,
                    gyro_fallback_allowed: false,
                    anchor_origin_cells: [0, 0],
                    packed_cell_dn: frame.read_only_binding(),
                    fused_frame_storage: fused.storage_binding()?,
                    patch_fused_enabled: true,
                    anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
                },
            )
            .map_err(gpu_error)?;
        Ok(())
    })
    .unwrap();
    rig.session.note_frame_not_submitted(1);
    assert!(rig.session.take_tile_results(1).unwrap().is_none(), "откат снял копию");
    // Слота нет в кольце: отказ, а не молчаливое «нет плиток».
    assert!(rig.session.request_tile_results(2).is_err());
    assert!(rig.session.take_tile_results(2).is_err());
    assert_no_validation_errors(&context);
}

#[test]
fn a_tile_copy_that_cannot_be_recorded_costs_the_frame_no_alignment_and_is_reported_once() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context);
    let frame = upload(&context, &cell_frame(TRUE_SHIFT, true), "tiles-frame");
    let baseline = rig.align(1, &frame);
    assert_eq!(baseline.status, InlineAlignStatus::AppliedImageFit);

    // Просьба без взвода слоя: буферов копии нет. Совмещение кадра выполнено так же, как без просьбы (E10).
    rig.session.request_tile_results(1).unwrap();
    let with_failed_copy = rig.align(1, &frame);
    assert_eq!(
        with_failed_copy, baseline,
        "отказ копии плиток не меняет итог совмещения"
    );
    assert!(
        !rig.session.has_pending_tile_results(1),
        "копия не записана — читать нечего"
    );
    assert!(rig.session.take_tile_results(1).unwrap().is_none());
    assert!(
        matches!(
            rig.session.take_tile_copy_failure(1).unwrap(),
            Some(MotionVulkanError::TileCopyNotPrepared { slot: 1 })
        ),
        "отказ назван и отдан журналу"
    );
    assert!(
        rig.session.take_tile_copy_failure(1).unwrap().is_none(),
        "отказ отдаётся один раз"
    );
    assert_eq!(
        rig.session.tile_copy_memory_bytes(),
        0,
        "запись кадра ничего не выделила"
    );

    // После взвода слоя та же просьба срабатывает; следующая запись без просьбы отказа не несёт.
    rig.session.prepare_tile_results().unwrap();
    rig.session.request_tile_results(1).unwrap();
    rig.align(1, &frame);
    assert!(rig.session.has_pending_tile_results(1));
    assert!(rig.session.take_tile_results(1).unwrap().is_some());
    assert!(!rig.session.has_pending_tile_results(1), "плитки отданы один раз");
    assert!(rig.session.take_tile_copy_failure(1).unwrap().is_none());
    // Слота нет в кольце: отказ, а не «ничего не было».
    assert!(rig.session.take_tile_copy_failure(2).is_err());
    assert!(!rig.session.has_pending_tile_results(2));
    assert_no_validation_errors(&context);
}
