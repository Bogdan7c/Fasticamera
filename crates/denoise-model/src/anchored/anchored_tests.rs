//! Тесты опорной памяти (`denoise-model::anchored`): проверяют реальные исходы, а не просто
//! вызовы — точность кодировки счёта, целочисленный сдвиг якоря на панораме, резкость на
//! субпиксельном сдвиге, подавление шума без сдвига среднего, отбраковку низкоконтрастного
//! движения по окну 3×3 и нетронутый текущий кадр при `count = 1`.

use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use camera_motion::{PixelDistance, StreamEpoch, StreamKey};
use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use crate::alignment::{FrameAlignment, PlanePoint, PlaneTransform};
use crate::candidates::NoiseCheckParams;
use crate::clip::{ClipLevel, SaturationLevel, SensorSaturation};
use crate::driver::FrameInput;
use crate::exposure::{ExposureRatio, FrameExposure};
use crate::ledger::{FoldAlignment, FrameDecision, FrameFacts, MemoryLedger};
use crate::noise_thresholds::{NoiseThresholds, SampleNoise};
use crate::params::{AccumulationLimit, AlignmentTolerance, HistorySampler, TemporalParams};
use crate::plane::{BayerLayout, ClipPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};

use super::count_byte::{ByteCount, MAX_ENCODABLE_COUNT};
use super::driver::{AnchoredError, AnchoredMemory, run_anchored_frame};
use super::sampler::{CellGrid, sample_cell_rgba};
use super::tracker::{AlignmentReference, AnchorFrameTracker, AnchorTrackerError};

fn geometry(width: u32, height: u32) -> PlaneGeometry {
    PlaneGeometry::new(
        PixelSize::new(width, height),
        PlaneOrigin { left: 0, top: 0 },
        BayerLayout::Bggr,
    )
    .unwrap()
}

fn params(sampler: HistorySampler, limit: f32) -> TemporalParams {
    TemporalParams {
        limit: AccumulationLimit::new(limit).unwrap(),
        sampler,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    }
}

fn uniform_noise(shot: f64, read: f64) -> SampleNoise {
    let model = NoiseModel::from_channels([ChannelNoise { shot, read }; 4]).unwrap();
    match NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    }) {
        NoiseThresholds::Ready(sample_noise) => sample_noise,
        NoiseThresholds::Unavailable(reason) => panic!("ожидалась готовая модель шума: {reason:?}"),
    }
}

fn stream_key() -> StreamKey {
    StreamKey {
        camera: CameraId::new("2").unwrap(),
        epoch: StreamEpoch(1),
    }
}

#[test]
fn byte_count_roundtrips_every_integer_and_half_step_and_preserves_saturation() {
    assert_eq!(ByteCount::encode(0.0, SensorSaturation::Saturated), 0);
    assert_eq!(ByteCount::decode(0), ByteCount::ABSENT);
    assert_eq!(ByteCount::encode(f32::NAN, SensorSaturation::Unsaturated), 0);
    for n in 1..=64 {
        for sat in [SensorSaturation::Unsaturated, SensorSaturation::Saturated] {
            let byte = ByteCount::encode(n as f32, sat);
            let decoded = ByteCount::decode(byte);
            assert_eq!(decoded.frames, n as f32, "n={n}");
            assert_eq!(decoded.saturation, sat, "n={n}");
        }
    }
    let half = ByteCount::decode(ByteCount::encode(12.5, SensorSaturation::Unsaturated));
    assert_eq!(half.frames, 12.5);
    assert_eq!(
        ByteCount::decode(ByteCount::encode(200.0, SensorSaturation::Unsaturated)).frames,
        MAX_ENCODABLE_COUNT
    );
}

#[test]
fn tracker_absorbs_arbitrary_pan_in_integer_cells_keeping_center_within_one_pixel() {
    let geom = geometry(128, 96);
    let mut tracker = AnchorFrameTracker::new();
    let center = PlanePoint { x: 64.0, y: 48.0 };
    // Панорама на 0,7 px по x и −1,3 px по y на каждом из 40 кадров (итого +28 / −52 px).
    for step_idx in 1..=40 {
        let total = PlaneTransform::translation(0.7 * f64::from(step_idx), -1.3 * f64::from(step_idx));
        let step = tracker
            .advance(
                &geom,
                FoldAlignment::Motion {
                    transform: total,
                    expected_error: PixelDistance(0.05),
                },
                AlignmentReference::AnchorFrame,
            )
            .unwrap();
        let mapped = step.frame_to_anchor.map(center).unwrap();
        assert!(
            (mapped.x - center.x).abs() <= 1.0001 && (mapped.y - center.y).abs() <= 1.0001,
            "кадр {step_idx}: центр ушёл в {mapped:?}"
        );
        // Обратная гомография возвращает точку обратно с машинной точностью.
        let roundtrip = step.anchor_to_frame.map(mapped).unwrap();
        assert!((roundtrip.x - center.x).abs() < 1e-9 && (roundtrip.y - center.y).abs() < 1e-9);
    }
    assert_eq!(tracker.origin_cells(), [14, -26]);
}

#[test]
fn cr5_sampler_is_exact_at_integer_nodes_and_preserves_constants() {
    let mut grid = CellGrid::zeros(8, 8);
    for cy in 0..8 {
        for cx in 0..8 {
            grid.set(cx, cy, [cx as f32 * 10.0, cy as f32 * 5.0, 42.0, -7.5]);
        }
    }
    let exact = sample_cell_rgba(&grid, 3.0, 4.0, HistorySampler::CatmullRom).unwrap();
    assert_eq!(exact, [30.0, 20.0, 42.0, -7.5]);
    // Постоянный канал сохраняется при любой дробной координате.
    let frac = sample_cell_rgba(&grid, 3.37, 4.61, HistorySampler::CatmullRom).unwrap();
    assert!((frac[2] - 42.0).abs() < 1e-5, "{frac:?}");
    assert!((frac[3] - (-7.5)).abs() < 1e-5, "{frac:?}");
    // Вне сетки — None.
    assert!(sample_cell_rgba(&grid, -0.01, 2.0, HistorySampler::CatmullRom).is_none());
    assert!(sample_cell_rgba(&grid, 7.01, 2.0, HistorySampler::CatmullRom).is_none());
}

#[test]
fn anchored_preserves_sharp_edges_under_repeated_subpixel_camera_motion() {
    // 20 кадров с субпиксельным сдвигом (0,73; −0,41) px/кадр — тест на отсутствие рекурсивного замыва.
    let geom = geometry(64, 64);
    let gains = GainPlane::unity(geom);
    let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
    let noise = uniform_noise(1.0e-5, 1.0e-7);
    let knobs = NoiseCheckParams::default();
    let cfg = params(HistorySampler::CatmullRom, 16.0);
    let exposure = FrameExposure::from_result(Duration::from_millis(16), 400);

    // Чистая сцена с резкой вертикальной ступенькой в непрерывных координатах мира.
    let render_scene = |shift_x: f64, shift_y: f64| -> MosaicPlane {
        let mut samples = vec![0.0_f32; geom.sample_count()];
        for y in 0..geom.height() {
            for x in 0..geom.width() {
                let wx = f64::from(x) + 0.5 + shift_x;
                let wy = f64::from(y) + 0.5 + shift_y;
                // Периодическая решётка шириной 8 px (4 ячейки): рекурсивное мыло быстро её убивает.
                let val = if ((wx / 4.0).sin() > 0.0) ^ ((wy / 6.0).sin() > 0.0) {
                    0.40
                } else {
                    0.10
                };
                samples[geom.index(x, y)] = val;
            }
        }
        MosaicPlane::new(geom, samples).unwrap()
    };

    let mut ledger = MemoryLedger::new();
    let mut tracker = AnchorFrameTracker::new();
    let mut memory: Option<AnchoredMemory> = None;
    let stream = stream_key();
    let mut last_output = None;

    for frame in 0..20u64 {
        let sx = 0.73 * frame as f64;
        let sy = -0.41 * frame as f64;
        let plane = render_scene(sx, sy);
        let alignment = if frame == 0 {
            FrameAlignment::AssumedStatic
        } else {
            FrameAlignment::Aligned {
                transform: PlaneTransform::translation(sx, sy),
                expected_error: PixelDistance(0.05),
            }
        };
        let decision = ledger.decide(
            &FrameFacts {
                stream: &stream,
                sequence: FrameSequence(frame + 1),
                noise: &NoiseThresholds::Ready(noise),
                alignment: &alignment,
                exposure,
            },
            cfg.alignment_tolerance,
        );
        let result = run_anchored_frame(
            &FrameInput {
                mosaic: &plane,
                gains: &gains,
                clip: &clip,
            },
            memory.as_ref(),
            &mut tracker,
            &decision,
            AlignmentReference::AnchorFrame,
            &knobs,
            &cfg,
            true,
        )
        .unwrap();
        memory = Some(result.memory);
        last_output = Some((plane, result.output));
    }

    let (truth, output) = last_output.unwrap();
    // Проверяем резкость внутри центральной области (вдали от краёв) — градиент должен сохраниться > 90 %.
    let mut grad_truth = 0.0_f64;
    let mut grad_out = 0.0_f64;
    for y in 12..52 {
        for x in 12..52 {
            let dt = f64::from(truth.value(x + 2, y) - truth.value(x, y));
            let do_ = f64::from(output.value(x + 2, y) - output.value(x, y));
            grad_truth += dt * dt;
            grad_out += do_ * do_;
        }
    }
    let ratio = (grad_out / grad_truth).sqrt();
    assert!(ratio > 0.90, "опорная память потеряла резкость: {ratio:.3}");
}

#[test]
fn patch3x3_rejects_low_contrast_moving_object_while_keeping_static_iso6400_noise() {
    let geom = geometry(48, 48);
    let gains = GainPlane::unity(geom);
    let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
    // ISO 6400-подобный шум: σ ≈ 0.015 при сигнале 0.05.
    let shot = 0.0036;
    let read = 5.0e-5;
    let noise = uniform_noise(shot, read);
    let knobs = NoiseCheckParams::default();
    let cfg = params(HistorySampler::CatmullRom, 16.0);
    let exposure = FrameExposure::from_result(Duration::from_millis(16), 6400);
    let sigma = (shot * 0.05 + read).sqrt();

    // Простой детерминированный ГПСЧ (xorshift64 + Бокс–Мюллер).
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u01 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    };
    let mut next_normal = || {
        let u1 = next_u01().max(1e-12);
        let u2 = next_u01();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    };

    let mut ledger = MemoryLedger::new();
    let mut tracker = AnchorFrameTracker::new();
    let mut memory: Option<AnchoredMemory> = None;
    let stream = stream_key();

    // 16 неподвижных шумных кадров: шум должен сжаться почти в 4 раза, а среднее не уехать.
    let mut last_static = None;
    for frame in 0..16u64 {
        let samples: Vec<f32> = (0..geom.sample_count())
            .map(|_| (0.05 + sigma * next_normal()) as f32)
            .collect();
        let plane = MosaicPlane::new(geom, samples).unwrap();
        let decision = ledger.decide(
            &FrameFacts {
                stream: &stream,
                sequence: FrameSequence(frame + 1),
                noise: &NoiseThresholds::Ready(noise),
                alignment: &FrameAlignment::AssumedStatic,
                exposure,
            },
            cfg.alignment_tolerance,
        );
        let res = run_anchored_frame(
            &FrameInput {
                mosaic: &plane,
                gains: &gains,
                clip: &clip,
            },
            memory.as_ref(),
            &mut tracker,
            &decision,
            AlignmentReference::AnchorFrame,
            &knobs,
            &cfg,
            true,
        )
        .unwrap();
        memory = Some(res.memory);
        last_static = Some(res.output);
    }
    let static_out = last_static.unwrap();
    let mean: f64 = static_out.values().iter().map(|&v| f64::from(v)).sum::<f64>() / static_out.values().len() as f64;
    let var: f64 = static_out
        .values()
        .iter()
        .map(|&v| {
            let d = f64::from(v) - mean;
            d * d
        })
        .sum::<f64>()
        / static_out.values().len() as f64;
    assert!((mean - 0.05).abs() < 0.002, "среднее уехало: {mean}");
    assert!(
        var.sqrt() < sigma / 3.2,
        "шум сжался слабо: {:.5} против идеального {:.5}",
        var.sqrt(),
        sigma / 4.0
    );

    // Кадр 17: в центре появляется слабоконтрастный движущийся объект (+2,0σ, который старая
    // одноячеечная проверка при s=2 пропускала со 100 % весом!).
    let mut moving_samples = vec![0.0_f32; geom.sample_count()];
    for y in 0..geom.height() {
        for x in 0..geom.width() {
            let in_object = (16..32).contains(&x) && (16..32).contains(&y);
            let base = if in_object { 0.05 + 2.0 * sigma } else { 0.05 };
            moving_samples[geom.index(x, y)] = (base + 0.1 * sigma * next_normal()) as f32;
        }
    }
    let moving_plane = MosaicPlane::new(geom, moving_samples).unwrap();
    let decision = ledger.decide(
        &FrameFacts {
            stream: &stream,
            sequence: FrameSequence(17),
            noise: &NoiseThresholds::Ready(noise),
            alignment: &FrameAlignment::AssumedStatic,
            exposure,
        },
        cfg.alignment_tolerance,
    );
    let moved = run_anchored_frame(
        &FrameInput {
            mosaic: &moving_plane,
            gains: &gains,
            clip: &clip,
        },
        memory.as_ref(),
        &mut tracker,
        &decision,
        AlignmentReference::AnchorFrame,
        &knobs,
        &cfg,
        true,
    )
    .unwrap();

    // Внутри объекта (ячейки 10..14) память сброшена (count = 1) и выход равен текущему кадру бит-в-бит!
    for cy in 10..14u32 {
        for cx in 10..14u32 {
            let cnt = ByteCount::decode(moved.memory.counts()[cy as usize * 24 + cx as usize]);
            assert_eq!(cnt.frames, 1.0, "движущийся объект ({cx},{cy}) не сбросил память");
            assert_eq!(
                moved.output.value(2 * cx, 2 * cy),
                moving_plane.value(2 * cx, 2 * cy),
                "при count=1 выход должен быть неперенесённым текущим кадром бит-в-бит"
            );
        }
    }
    // Фон (ячейка 2, 2) остался накоплен до 16 кадров.
    let bg_cnt = ByteCount::decode(moved.memory.counts()[2 * 24 + 2]);
    assert!(bg_cnt.frames >= 15.0, "фон сбросился: {bg_cnt:?}");
}

#[test]
fn exposure_change_keeps_memory_aligned_without_ghosting_or_reset() {
    let geom = geometry(16, 16);
    let gains = GainPlane::new(geom, &vec![1.5_f32; geom.sample_count()]).unwrap();
    let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
    let noise = uniform_noise(1.0e-4, 1.0e-6);
    let knobs = NoiseCheckParams::default();
    let cfg = params(HistorySampler::CatmullRom, 8.0);
    let exp1 = ExposureProduct::from_result(Duration::from_millis(10), 400).unwrap();
    let exp2 = ExposureProduct::from_result(Duration::from_millis(20), 400).unwrap();
    let ratio = ExposureRatio::between(exp2, exp1).unwrap();
    assert!((ratio.value() - 2.0).abs() < 1e-9);

    let plane1 = MosaicPlane::new(geom, vec![0.15_f32; geom.sample_count()]).unwrap();
    let plane2 = MosaicPlane::new(geom, vec![0.30_f32; geom.sample_count()]).unwrap();
    let mut tracker = AnchorFrameTracker::new();
    let r1 = run_anchored_frame(
        &FrameInput {
            mosaic: &plane1,
            gains: &gains,
            clip: &clip,
        },
        None,
        &mut tracker,
        &FrameDecision::Restart(crate::RestartReason::FirstFrame),
        AlignmentReference::AnchorFrame,
        &knobs,
        &cfg,
        true,
    )
    .unwrap();
    let r2 = run_anchored_frame(
        &FrameInput {
            mosaic: &plane2,
            gains: &gains,
            clip: &clip,
        },
        Some(&r1.memory),
        &mut tracker,
        &FrameDecision::Fold(crate::FoldPlan {
            exposure_ratio: ratio,
            alignment: FoldAlignment::AssumedStatic,
            noise,
            skipped_frames: 0,
        }),
        AlignmentReference::AnchorFrame,
        &knobs,
        &cfg,
        true,
    )
    .unwrap();
    let cnt = ByteCount::decode(r2.memory.counts()[0]);
    assert_eq!(cnt.frames, 2.0, "смена экспозиции не должна сбрасывать память");
    assert!(
        (r2.output.value(0, 0) - 0.30).abs() < 1e-3,
        "выход уехал: {}",
        r2.output.value(0, 0)
    );
}

#[test]
fn tracker_rejects_singular_transform_without_mutating_state_and_composes_previous_frame() {
    let geom = geometry(64, 64);
    let mut tracker = AnchorFrameTracker::new();
    let step1 = tracker
        .advance(
            &geom,
            FoldAlignment::Motion {
                transform: PlaneTransform::translation(2.4, -1.6),
                expected_error: PixelDistance(0.05),
            },
            AlignmentReference::PreviousFrame,
        )
        .unwrap();
    assert_eq!(step1.shift_cells, [1, -1]);
    let saved_origin = tracker.origin_cells();

    let singular = PlaneTransform::from_matrix([[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]]);
    let err = tracker
        .advance(
            &geom,
            FoldAlignment::Motion {
                transform: singular,
                expected_error: PixelDistance(0.05),
            },
            AlignmentReference::AnchorFrame,
        )
        .unwrap_err();
    assert_eq!(err, AnchorTrackerError::SingularTransform);
    assert_eq!(
        tracker.origin_cells(),
        saved_origin,
        "ошибка не должна портить состояние трекера"
    );

    // Второй последовательный шаг по PreviousFrame складывается с первым: (2.4, -1.6) + (1.6, -2.4) = (4.0, -4.0).
    let step2 = tracker
        .advance(
            &geom,
            FoldAlignment::Motion {
                transform: PlaneTransform::translation(1.6, -2.4),
                expected_error: PixelDistance(0.05),
            },
            AlignmentReference::PreviousFrame,
        )
        .unwrap();
    assert_eq!(tracker.origin_cells(), [2, -2]);
    let center = PlanePoint { x: 32.0, y: 32.0 };
    let mapped = step2.frame_to_anchor.map(center).unwrap();
    assert!((mapped.x - center.x).abs() < 1e-9 && (mapped.y - center.y).abs() < 1e-9);
}

#[test]
fn missing_memory_errors_and_clipped_or_negative_samples_obey_invariants() {
    let geom = geometry(16, 16);
    let gains = GainPlane::unity(geom);
    let clip = ClipPlane::uniform(geom, ClipLevel::new(0.8).unwrap());
    let noise = uniform_noise(1.0e-4, 2.0e-4);
    let knobs = NoiseCheckParams::default();
    let cfg = params(HistorySampler::CatmullRom, 8.0);
    let plane_neg = MosaicPlane::new(geom, vec![-0.01_f32; geom.sample_count()]).unwrap();
    let fold = FrameDecision::Fold(crate::FoldPlan {
        exposure_ratio: ExposureRatio::UNITY,
        alignment: FoldAlignment::AssumedStatic,
        noise,
        skipped_frames: 0,
    });
    let mut tracker = AnchorFrameTracker::new();
    let err = run_anchored_frame(
        &FrameInput {
            mosaic: &plane_neg,
            gains: &gains,
            clip: &clip,
        },
        None,
        &mut tracker,
        &fold,
        AlignmentReference::AnchorFrame,
        &knobs,
        &cfg,
        true,
    )
    .unwrap_err();
    assert_eq!(err, AnchoredError::MissingMemory);

    // Ячейка (0, 0): полностью обрезана (все 4 канала ≥ 0,8) → помечена насыщением и бит-в-бит.
    // Ячейка (1, 0): обрезан только один канал (2, 0) → обрезанный канал бит-в-бит, остальные 3 канала копятся!
    let mut s1 = vec![-0.01_f32; geom.sample_count()];
    for oy in 0..2 {
        for ox in 0..2 {
            s1[geom.index(ox, oy)] = 0.85;
        }
    }
    s1[geom.index(2, 0)] = 0.85;
    let p1 = MosaicPlane::new(geom, s1).unwrap();
    let mut s2 = vec![-0.005_f32; geom.sample_count()];
    for oy in 0..2 {
        for ox in 0..2 {
            s2[geom.index(ox, oy)] = 0.90;
        }
    }
    s2[geom.index(2, 0)] = 0.90;
    let p2 = MosaicPlane::new(geom, s2).unwrap();

    let r1 = run_anchored_frame(
        &FrameInput {
            mosaic: &p1,
            gains: &gains,
            clip: &clip,
        },
        None,
        &mut tracker,
        &FrameDecision::Restart(crate::RestartReason::FirstFrame),
        AlignmentReference::AnchorFrame,
        &knobs,
        &cfg,
        true,
    )
    .unwrap();
    let r2 = run_anchored_frame(
        &FrameInput {
            mosaic: &p2,
            gains: &gains,
            clip: &clip,
        },
        Some(&r1.memory),
        &mut tracker,
        &fold,
        AlignmentReference::AnchorFrame,
        &knobs,
        &cfg,
        true,
    )
    .unwrap();
    // Полностью обрезанная ячейка (0, 0) отдана бит-в-бит из текущего кадра и помечена насыщением.
    assert_eq!(r2.output.value(0, 0), 0.90);
    let clip_cnt = ByteCount::decode(r2.memory.counts()[0]);
    assert_eq!(clip_cnt.saturation, SensorSaturation::Saturated);
    assert_eq!(clip_cnt.frames, 1.0);
    // Частично обрезанная ячейка (1, 0): обрезанный канал (2, 0) бит-в-бит, честный канал (3, 0) накопился!
    assert_eq!(r2.output.value(2, 0), 0.90);
    let partial_cnt = ByteCount::decode(r2.memory.counts()[1]);
    assert_eq!(partial_cnt.saturation, SensorSaturation::Unsaturated);
    assert_eq!(partial_cnt.frames, 2.0);
    assert!((r2.output.value(3, 0) - (-0.0075)).abs() < 5e-4);
    // Отрицательная необрезанная ячейка (4, 4) накопилась (count = 2) и осталась отрицательной (среднее ≈ -0.0075).
    let neg_cnt = ByteCount::decode(r2.memory.counts()[4 * 8 + 4]);
    assert_eq!(neg_cnt.frames, 2.0);
    assert!(
        (r2.output.value(8, 8) - (-0.0075)).abs() < 5e-4,
        "отрицательный отсчёт уехал: {}",
        r2.output.value(8, 8)
    );
}

#[test]
fn tracker_snapshot_and_restore_rollback_aborted_step() {
    let geom = geometry(128, 96);
    let mut tracker = AnchorFrameTracker::new();
    let step1 = tracker
        .advance(
            &geom,
            FoldAlignment::Motion {
                transform: PlaneTransform::translation(6.0, -4.0),
                expected_error: PixelDistance(0.05),
            },
            AlignmentReference::PreviousFrame,
        )
        .unwrap();
    let snap = tracker.snapshot();
    let origin_before = tracker.origin_cells();
    assert_eq!(origin_before, step1.shift_cells);

    let aborted = tracker
        .advance(
            &geom,
            FoldAlignment::Motion {
                transform: PlaneTransform::translation(10.0, 8.0),
                expected_error: PixelDistance(0.05),
            },
            AlignmentReference::PreviousFrame,
        )
        .unwrap();
    assert_ne!(tracker.origin_cells(), origin_before);
    assert_ne!(aborted.shift_cells, [0, 0]);

    tracker.restore(snap);
    assert_eq!(tracker.origin_cells(), origin_before);
    let replay = tracker
        .advance(
            &geom,
            FoldAlignment::Motion {
                transform: PlaneTransform::translation(10.0, 8.0),
                expected_error: PixelDistance(0.05),
            },
            AlignmentReference::PreviousFrame,
        )
        .unwrap();
    assert_eq!(replay, aborted);
}
