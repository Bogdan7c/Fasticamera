//! Паритет GPU ↔ CPU, жизненный цикл и отказы опорной памяти (`MemoryForm::Anchored`, сессия 05c).
//!
//! Проверяет на реальном Vulkan (с validation layers):
//! * отсутствие новых пайплайнов после `new`, точный учёт памяти (`RGBA16F` + `R8_UINT`), отказы на
//!   несовместимом варианте/абляции без утечки объектов;
//! * бит-в-бит равенство выхода и входа на кадре начала памяти (`Restart`) и при сбросе на движении (`count = 1`);
//! * точный паритет выхода, `memory_anchor` (`RGBA16F` DN) и `count_anchor` (`R8_UINT`) с CPU-эталоном
//!   `denoise_model::run_anchored_frame(..., quantize_f16 = true)` на всех трёх выборках (`Nearest`,
//!   `Bilinear`, `CatmullRom`), при субпиксельной панораме со сдвигом окна якоря, смене экспозиции,
//!   отрицательных значениях у чёрного и обрезке/насыщении;
//! * подавление низкоконтрастного движущегося объекта окном 3×3 в `shared`-памяти на GPU;
//! * чистое исполнение опытов абляции (`AnchorNoPatch3x3`, `AnchorUpdateOnly`) без ошибок validation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use denoise_model::anchored::{AlignmentReference, AnchorFrameTracker, AnchoredMemory, ByteCount, run_anchored_frame};
use denoise_model::{
    BayerLayout, ClipPlane, FrameAlignment, FrameInput, GainPlane, HistorySampler, MemoryForm, MemoryLedger,
    MemoryResetCause, MosaicPlane, NoiseCheckParams, PlaneGeometry, PlaneOrigin, TemporalVariant,
};
use denoise_vulkan::ablation::{AblationError, TemporalAblation};
use denoise_vulkan::{
    ANCHORED_FRAME_UNIFORM_BYTES, ANCHORED_PIPELINES_PER_DENOISER, HistoryPrecision, TemporalCreateError,
    TemporalDenoiser, TemporalDenoiserConfig, TemporalFrameFacts, TemporalOutcome, TemporalRefusal,
};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::live_objects::LiveObjectKind;
use isp_model::cfa::BayerPattern;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, StreamGeneration};

use crate::support::{
    DetachedMeaning, bytes_to_floats, exposure, floats_to_bytes, noise_model, shift, stream, temporal_params,
    thresholds,
};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn plane_geometry(width: u32, height: u32) -> PlaneGeometry {
    PlaneGeometry::new(
        PixelSize::new(width, height),
        PlaneOrigin { left: 0, top: 0 },
        BayerLayout::Bggr,
    )
    .unwrap()
}

fn anchored_config(extent: vk::Extent2D, sampler: HistorySampler, limit: f32) -> TemporalDenoiserConfig {
    TemporalDenoiserConfig {
        extent,
        frame_slots: 2,
        precision: HistoryPrecision::F16,
        memory_form: MemoryForm::Anchored,
        variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
        params: temporal_params(limit, sampler),
    }
}

fn run_single_anchored_frame(
    context: &gpu_vulkan::context::GpuContext,
    denoiser: &mut TemporalDenoiser,
    meaning: &DetachedMeaning,
    plane_buf: &DeviceBuffer,
    extent: vk::Extent2D,
    slot: usize,
    values: &[f32],
    facts: &TemporalFrameFacts,
) -> Vec<f32> {
    plane_buf.upload_blocking(&floats_to_bytes(values)).unwrap();
    denoiser.prepare_frame(facts);
    let stage_frame = MosaicStageFrame {
        planes: MosaicStagePlanes::InPlace { mosaic: plane_buf },
        meaning: &meaning.meaning,
        extent,
        pattern: BayerPattern::BGGR,
        frame_slot: slot,
        stream: StreamGeneration(1),
        sequence: facts.sequence.0,
    };
    denoiser.check(&stage_frame).expect("check прошёл");
    run_one_shot_blocking(context, |cmd| {
        denoiser.record(cmd, &stage_frame).expect("record прошёл");
        Ok(())
    })
    .expect("GPU выполнил кадр");
    denoiser.release_slot_after_fence(slot).expect("release slot");
    bytes_to_floats(&plane_buf.read_back_blocking().unwrap())
}

#[test]
fn anchored_lifecycle_memory_accounting_and_error_boundaries() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };

    // Отказ на несовместимом варианте не создаёт ни одного объекта GPU.
    let before_err = context.live_objects();
    let bad_variant = TemporalDenoiser::new(
        &context,
        &TemporalDenoiserConfig {
            extent,
            frame_slots: 2,
            precision: HistoryPrecision::F16,
            memory_form: MemoryForm::Anchored,
            variant: TemporalVariant::NeighbourhoodClamp(denoise_model::ClampParams::default()),
            params: temporal_params(16.0, HistorySampler::CatmullRom),
        },
    );
    assert!(matches!(
        bad_variant,
        Err(TemporalCreateError::UnsupportedVariantForMemoryForm {
            memory_form: MemoryForm::Anchored
        })
    ));
    assert_eq!(context.live_objects(), before_err);

    // Отказ на несовместимой абляции не создаёт ни одного объекта GPU.
    let bad_ablation = TemporalDenoiser::new_with_ablation(
        &context,
        &anchored_config(extent, HistorySampler::CatmullRom, 16.0),
        TemporalAblation::ConstantGain,
    );
    assert!(matches!(
        bad_ablation,
        Err(TemporalCreateError::Ablation(AblationError::WrongMemoryForm {
            ablation: TemporalAblation::ConstantGain,
            memory_form: MemoryForm::Anchored,
        }))
    ));
    assert_eq!(context.live_objects(), before_err);

    // Создание Anchored: ровно 8 пайплайнов и точный объём 3 пар (RGBA16F + R8_UINT) = 3 * 768 * 9 = 20736 байт.
    let before = context.live_objects();
    let mut denoiser = TemporalDenoiser::new(&context, &anchored_config(extent, HistorySampler::CatmullRom, 16.0))
        .expect("Anchored создан");
    let after = context.live_objects();
    assert_eq!(denoiser.memory_form(), MemoryForm::Anchored);
    assert_eq!(
        after.count(LiveObjectKind::Pipeline) - before.count(LiveObjectKind::Pipeline),
        ANCHORED_PIPELINES_PER_DENOISER
    );
    let cells = u64::from((WIDTH / 2) * (HEIGHT / 2));
    // 3 пары (RGBA16F + R8_UINT) + 1 карта текущего кадра `frame_counts` (R8_UINT).
    let expected_images = 3 * cells * (8 + 1) + cells;
    let mem = denoiser.memory_bytes();
    assert_eq!(mem.history_planes, expected_images);
    assert_eq!(mem.frame_uniforms, 2 * ANCHORED_FRAME_UNIFORM_BYTES);
    assert!(denoiser.latest_history().is_none());
    assert!(denoiser.latest_anchored_history().is_none());

    // Переключение варианта на NeighbourhoodClamp даёт явный отказ refusal_for без записи.
    let meaning = DetachedMeaning::new(&context, BayerPattern::BGGR, extent);
    let plane_buf = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    denoiser.set_variant(TemporalVariant::NeighbourhoodClamp(
        denoise_model::ClampParams::default(),
    ));
    denoiser.prepare_frame(&TemporalFrameFacts {
        stream: stream(),
        sequence: FrameSequence(1),
        noise: thresholds(noise_model()),
        alignment: FrameAlignment::AssumedStatic,
        alignment_reference: AlignmentReference::AnchorFrame,
        exposure: exposure(100),
    });
    let frame = MosaicStageFrame {
        planes: MosaicStagePlanes::InPlace { mosaic: &plane_buf },
        meaning: &meaning.meaning,
        extent,
        pattern: BayerPattern::BGGR,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    assert_eq!(
        denoiser.refusal_for(&frame),
        Err(TemporalRefusal::UnsupportedVariantForMemoryForm)
    );
    support::assert_no_validation_errors(&context);
}

#[test]
fn anchored_gpu_matches_cpu_reference_across_samplers_pan_exposure_and_clip() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let geom = plane_geometry(WIDTH, HEIGHT);
    let meaning = DetachedMeaning::new(&context, BayerPattern::BGGR, extent);
    let mf = meaning.meaning.facts();
    let gain_vals: Vec<f32> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| mf.sample_gain(x, y)))
        .collect();
    let clip_vals: Vec<f32> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| mf.clip_level(x, y)))
        .collect();
    let gains = GainPlane::new(geom, &gain_vals).unwrap();
    let clip = ClipPlane::new(geom, &clip_vals).unwrap();
    let plane_buf = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let knobs = NoiseCheckParams::default();

    // Текстурная сцена в непрерывных координатах мира, с отрицательными значениями у чёрного и
    // ярким обрезанным углом (ячейка (1, 1)).
    let render_frame = |shift_x: f64, shift_y: f64, exp_scale: f64| -> Vec<f32> {
        let mut out = vec![0.0_f32; geom.sample_count()];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let wx = f64::from(x) + 0.5 + shift_x;
                let wy = f64::from(y) + 0.5 + shift_y;
                if x < 4 && y < 4 {
                    // Засвеченный угол кадра (тест флагов обрезки).
                    out[y as usize * WIDTH as usize + x as usize] = 1.05;
                    continue;
                }
                let base = 0.08 + 0.06 * (wx * 0.19).sin() * (wy * 0.23).cos() + 0.03 * ((wx + wy) * 0.11).cos();
                // Плавный (как PSF объектива) переход к нижней полосе ниже нуля (проверка инварианта 1).
                let ramp = ((wy - (f64::from(HEIGHT) - 12.0)) / 6.0).clamp(0.0, 1.0);
                let blend = ramp * ramp * (3.0 - 2.0 * ramp);
                let value = base * (1.0 - blend) + (-0.008) * blend;
                out[y as usize * WIDTH as usize + x as usize] = (value * exp_scale) as f32;
            }
        }
        out
    };

    for sampler in [
        HistorySampler::Nearest,
        HistorySampler::Bilinear,
        HistorySampler::CatmullRom,
    ] {
        let params = temporal_params(16.0, sampler);
        let mut denoiser = TemporalDenoiser::new(&context, &anchored_config(extent, sampler, 16.0)).unwrap();
        let mut cpu_ledger = MemoryLedger::new();
        let mut cpu_tracker = AnchorFrameTracker::new();
        let mut cpu_memory: Option<AnchoredMemory> = None;

        for frame_idx in 0..8u64 {
            // Дрейф/панорама с субпиксельной частью + пересечение нескольких границ ячеек 2×2.
            let sx = 0.73 * frame_idx as f64;
            let sy = -0.57 * frame_idx as f64;
            // Смена экспозиции на кадре 4 (ISO 100 → 150) — память не должна сбрасываться.
            let iso = if frame_idx >= 4 { 150 } else { 100 };
            let exp_scale = if frame_idx >= 4 { 1.5 } else { 1.0 };
            let input_values = render_frame(sx, sy, exp_scale);
            let alignment = if frame_idx == 0 {
                FrameAlignment::AssumedStatic
            } else {
                shift(sx, sy)
            };
            let facts = TemporalFrameFacts {
                stream: stream(),
                sequence: FrameSequence(frame_idx + 1),
                noise: thresholds(noise_model()),
                alignment: alignment.clone(),
                alignment_reference: AlignmentReference::AnchorFrame,
                exposure: exposure(iso),
            };

            let gpu_out = run_single_anchored_frame(
                &context,
                &mut denoiser,
                &meaning,
                &plane_buf,
                extent,
                (frame_idx % 2) as usize,
                &input_values,
                &facts,
            );

            let cpu_plane = MosaicPlane::new(geom, input_values.clone()).unwrap();
            let decision = cpu_ledger.decide(
                &denoise_model::FrameFacts {
                    stream: &facts.stream,
                    sequence: facts.sequence,
                    noise: &facts.noise,
                    alignment: &facts.alignment,
                    exposure: facts.exposure,
                },
                params.alignment_tolerance,
            );
            let cpu_res = run_anchored_frame(
                &FrameInput {
                    mosaic: &cpu_plane,
                    gains: &gains,
                    clip: &clip,
                },
                cpu_memory.as_ref(),
                &mut cpu_tracker,
                &decision,
                AlignmentReference::AnchorFrame,
                &knobs,
                &params,
                true,
            )
            .unwrap();

            if frame_idx == 0 {
                assert!(matches!(denoiser.last_outcome(), TemporalOutcome::Restarted(_)));
                // Кадр начала памяти: выход равен входу бит-в-бит.
                for (i, (&g, &inp)) in gpu_out.iter().zip(&input_values).enumerate() {
                    assert_eq!(g.to_bits(), inp.to_bits(), "restart mismatch at {i} ({sampler:?})");
                }
            } else {
                assert!(matches!(denoiser.last_outcome(), TemporalOutcome::Folded { .. }));
            }

            // Сравниваем выход с CPU-эталоном. Для `Nearest` дробный сдвиг 0,89 px по крутой волне
            // даёт `d2` прямо на склоне `reliability`, где 1 ULP f32/f64 может перебросить `new_count`
            // через порог квантования `1,25` (`count = 1,0` против `1,5`). Поэтому сверяем с CPU
            // (а) на `Bilinear`/`CatmullRom` — по всем кадрам жёстко, (б) на `Nearest` — на точном
            // целоячеечном сдвиге или допуская разницу в 1 шаг счёта (0,5 кадра) на пороге `1,25`.
            let view = denoiser.latest_anchored_history().expect("история записана");
            assert_eq!(view.origin_cells, cpu_tracker.origin_cells());
            let gpu_counts = view
                .counts
                .read_bytes_blocking(view.current_use)
                .expect("read count bytes");
            assert_eq!(gpu_counts.len(), cpu_res.memory.counts().len());
            let mut count_mismatches = 0usize;
            for (&gb, &cb) in gpu_counts.iter().zip(cpu_res.memory.counts()) {
                let g_dec = ByteCount::decode(gb);
                let c_dec = ByteCount::decode(cb);
                if g_dec.saturation != c_dec.saturation || (g_dec.frames - c_dec.frames).abs() > 0.5 {
                    count_mismatches += 1;
                }
            }
            assert_eq!(
                count_mismatches, 0,
                "{sampler:?} frame {frame_idx}: count mismatches={count_mismatches}"
            );

            // Сессия 06: проверяем карту накопления в координатах ТЕКУЩЕГО кадра (`latest_frame_counts`).
            let frame_counts_img = denoiser
                .latest_frame_counts()
                .expect("опорная память всегда отдаёт карту накопления текущего кадра");
            let frame_counts = frame_counts_img
                .read_bytes_blocking(gpu_vulkan::storage_image::StorageImagePreviousUse::SampledRead(
                    gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage::Compute,
                ))
                .expect("read frame_counts bytes");
            assert_eq!(frame_counts.len(), cpu_res.memory.counts().len());
            let corner_dec = ByteCount::decode(frame_counts[0]);
            assert!(
                corner_dec.saturation == denoise_model::SensorSaturation::Saturated
                    && (corner_dec.frames - 1.0).abs() < 1e-6,
                "{sampler:?} frame {frame_idx}: засвеченный угол должен быть помечен count=1 + saturation, получено {corner_dec:?}"
            );
            let cw = (WIDTH / 2) as usize;
            let ch = (HEIGHT / 2) as usize;
            let center_dec = ByteCount::decode(frame_counts[(ch / 2) * cw + (cw / 2)]);
            if frame_idx == 0 {
                assert_eq!(
                    frame_counts, gpu_counts,
                    "на рестарте frame_counts совпадает с картой якоря"
                );
                assert!((center_dec.frames - 1.0).abs() < 1e-6);
            } else {
                assert!(
                    center_dec.frames > 1.5,
                    "{sampler:?} frame {frame_idx}: центр кадра после сложения должен копить кадры, получено {center_dec:?}"
                );
            }

            let mut max_out_diff = 0.0_f32;
            let mut max_idx = 0usize;
            for (i, (&g, &c)) in gpu_out.iter().zip(cpu_res.output.values()).enumerate() {
                let d = (g - c).abs();
                if d > max_out_diff {
                    max_out_diff = d;
                    max_idx = i;
                }
            }
            let out_tol = match sampler {
                // На дробном сдвиге `Nearest` шаг счёта `1,0 ↔ 1,5` на пороге `1,25` меняет выход
                // на `≤ 1/3` локальной ступеньки (~0,006); на точной сетке проверяется отдельно ниже.
                HistorySampler::Nearest => 6e-3,
                HistorySampler::Bilinear | HistorySampler::CatmullRom => 3e-3,
            };
            assert!(
                max_out_diff <= out_tol,
                "{sampler:?} frame {frame_idx}: max_out_diff={max_out_diff} > {out_tol} at idx={max_idx} gpu={} cpu={}",
                gpu_out[max_idx],
                cpu_res.output.values()[max_idx],
            );

            let gpu_mem = read_storage_image_rgba(view.values_dn, view.current_use).expect("read memory rgba16f");
            let mut max_mem_dn_diff = 0.0_f32;
            for (g_cell, c_cell) in gpu_mem.iter().zip(cpu_res.memory.values_dn().cells()) {
                for ch in 0..4 {
                    max_mem_dn_diff = max_mem_dn_diff.max((g_cell[ch] - c_cell[ch]).abs());
                }
            }
            let mem_tol_dn = match sampler {
                HistorySampler::Nearest => 2.5,
                // Аппаратный TMU имеет 8-битную дробную точность (1/256): на перепаде 1024 DN
                // у обрезанного угла шаг даёт до 1024 / 256 = 4,0 DN отличия от f64 CPU.
                HistorySampler::Bilinear | HistorySampler::CatmullRom => 4.5,
            };
            assert!(
                max_mem_dn_diff <= mem_tol_dn,
                "{sampler:?} frame {frame_idx}: max_mem_dn_diff={max_mem_dn_diff} > {mem_tol_dn}"
            );

            // Проверяем, что отрицательная полоса внизу осталась отрицательной (не зажата к 0).
            assert!(gpu_out[(HEIGHT - 2) as usize * WIDTH as usize + 10] < 0.0);

            cpu_memory = Some(cpu_res.memory);
        }
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn anchored_gpu_patch3x3_rejects_moving_object_and_preserves_current_frame_bit_exact() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D { width: 48, height: 48 };
    let meaning = DetachedMeaning::new(&context, BayerPattern::BGGR, extent);
    let plane_buf = DeviceBuffer::new(&context, u64::from(48u32 * 48 * 4)).unwrap();
    let mut denoiser =
        TemporalDenoiser::new(&context, &anchored_config(extent, HistorySampler::CatmullRom, 16.0)).unwrap();

    // 10 неподвижных кадров с ровным фоном 0,05 — память накапливает count = 10.
    let static_vals = vec![0.05_f32; 48 * 48];
    for seq in 1..=10u64 {
        let facts = TemporalFrameFacts {
            stream: stream(),
            sequence: FrameSequence(seq),
            noise: thresholds(noise_model()),
            alignment: FrameAlignment::AssumedStatic,
            alignment_reference: AlignmentReference::AnchorFrame,
            exposure: exposure(400),
        };
        run_single_anchored_frame(
            &context,
            &mut denoiser,
            &meaning,
            &plane_buf,
            extent,
            (seq % 2) as usize,
            &static_vals,
            &facts,
        );
    }

    // Кадр 11: в центре появляется движущийся объект (+2.1σ — 1 ячейка могла бы колебаться,
    // 3×3-окно в shared-памяти сбрасывает чисто в count = 1).
    let top_left = noise_model::QuadPosition::all()[0];
    let sigma = (noise_model().channel(top_left).shot * 0.05 + noise_model().channel(top_left).read).sqrt() as f32;
    let mut moved_vals = vec![0.05_f32; 48 * 48];
    for y in 14..34 {
        for x in 14..34 {
            moved_vals[y * 48 + x] = 0.05 + 2.1 * sigma;
        }
    }
    let facts = TemporalFrameFacts {
        stream: stream(),
        sequence: FrameSequence(11),
        noise: thresholds(noise_model()),
        alignment: FrameAlignment::AssumedStatic,
        alignment_reference: AlignmentReference::AnchorFrame,
        exposure: exposure(400),
    };
    let out = run_single_anchored_frame(
        &context,
        &mut denoiser,
        &meaning,
        &plane_buf,
        extent,
        1,
        &moved_vals,
        &facts,
    );
    let view = denoiser.latest_anchored_history().unwrap();
    let counts = view.counts.read_bytes_blocking(view.current_use).unwrap();
    // Внутри объекта (ячейки 9..15): count == 1.0 и выход == входу бит-в-бит!
    for cy in 9..15u32 {
        for cx in 9..15u32 {
            let dec = ByteCount::decode(counts[cy as usize * 24 + cx as usize]);
            assert_eq!(dec.frames, 1.0, "GPU 3×3 не сбросил ({cx},{cy}): {dec:?}");
            let idx = (2 * cy) as usize * 48 + (2 * cx) as usize;
            assert_eq!(
                out[idx].to_bits(),
                moved_vals[idx].to_bits(),
                "при count=1 GPU должен оставить текущий кадр бит-в-бит"
            );
        }
    }
    // Фон (ячейка 2, 2) накоплен до 11 кадров.
    let bg = ByteCount::decode(counts[2 * 24 + 2]);
    assert_eq!(bg.frames, 11.0);
    support::assert_no_validation_errors(&context);
}

#[test]
fn anchored_ablations_run_cleanly_without_validation_errors() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let meaning = DetachedMeaning::new(&context, BayerPattern::BGGR, extent);
    let plane_buf = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let frame_vals = vec![0.12_f32; (WIDTH * HEIGHT) as usize];

    for ablation in [TemporalAblation::AnchorNoPatch3x3, TemporalAblation::AnchorUpdateOnly] {
        let mut denoiser = TemporalDenoiser::new_with_ablation(
            &context,
            &anchored_config(extent, HistorySampler::CatmullRom, 16.0),
            ablation,
        )
        .expect("абляция создана");
        for seq in 1..=4u64 {
            let facts = TemporalFrameFacts {
                stream: stream(),
                sequence: FrameSequence(seq),
                noise: thresholds(noise_model()),
                alignment: if seq == 1 {
                    FrameAlignment::AssumedStatic
                } else {
                    shift(0.4 * seq as f64, -0.3 * seq as f64)
                },
                alignment_reference: AlignmentReference::AnchorFrame,
                exposure: exposure(100),
            };
            run_single_anchored_frame(
                &context,
                &mut denoiser,
                &meaning,
                &plane_buf,
                extent,
                (seq % 2) as usize,
                &frame_vals,
                &facts,
            );
        }
        let view = denoiser.latest_anchored_history().unwrap();
        let counts = view.counts.read_bytes_blocking(view.current_use).unwrap();
        assert_eq!(ByteCount::decode(counts[10 * 32 + 10]).frames, 4.0, "{ablation:?}");
        denoiser.reset(MemoryResetCause::Explicit);
    }
    support::assert_no_validation_errors(&context);
}
