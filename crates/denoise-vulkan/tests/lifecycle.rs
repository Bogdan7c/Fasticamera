//! Жизненный цикл слоя: начало и сброс памяти бит-в-бит, «нет движения» и «нет модели шума» с различимой
//! причиной, отказы шва, учёт байт GPU и то, что все пайплайны созданы в `new`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use camera_motion::{NoMotionReason, PixelDistance};
use denoise_model::{
    AlignmentTolerance, FrameAlignment, HistorySampler, MemoryResetCause, NoiseCheckParams, NoiseThresholds,
    RestartReason, TemporalVariant,
};
use denoise_vulkan::{
    FRAME_UNIFORM_BYTES, HistoryPrecision, MemoryForm, PIPELINES_PER_DENOISER, TemporalDenoiser,
    TemporalDenoiserConfig, TemporalOutcome, TemporalRefusal,
};
use gpu_vulkan::live_objects::LiveObjectKind;
use noise_model::NoModelReason;
use support::{Bench, exposure, noise_model, shift, temporal_params, thresholds};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn static_frame(bench: &Bench, seed: u64) -> Vec<f32> {
    bench.noisy_frame(&noise_model(), seed, |x, _| if x < 8 { 0.001 } else { 0.3 })
}

/// Прогнать кадр с фактами `noise`, `alignment` и проверить, что выход — вход бит-в-бит, а карта — 1 везде.
fn assert_restart_bit_exact(bench: &mut Bench, seed: u64, noise: NoiseThresholds, alignment: FrameAlignment) {
    let values = static_frame(bench, seed);
    let facts = bench.facts(noise, alignment, exposure(100));
    let result = bench.run_gpu(&values, &facts).unwrap();
    let input_bits: Vec<u32> = values.iter().map(|value| value.to_bits()).collect();
    let output_bits: Vec<u32> = result.output.iter().map(|value| value.to_bits()).collect();
    assert_eq!(output_bits, input_bits, "начало памяти: выход = вход бит-в-бит");
    assert!(result.memory.counts().counts().iter().all(|count| *count == 1.0));
    bench.advance();
}

fn fold_frame(bench: &mut Bench, seed: u64) -> support::GpuFrame {
    let values = static_frame(bench, seed);
    let facts = bench.facts(thresholds(noise_model()), shift(0.0, 0.0), exposure(100));
    let result = bench.run_gpu(&values, &facts).unwrap();
    bench.advance();
    result
}

#[test]
fn first_frame_and_frame_after_reset_equal_the_input_and_name_the_reason() {
    let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F16, 16.0) else {
        return;
    };
    assert_eq!(bench.denoiser.last_outcome(), &TemporalOutcome::NoFrameYet);
    assert_restart_bit_exact(&mut bench, 1, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Restarted(RestartReason::FirstFrame)
    );
    let folded = fold_frame(&mut bench, 2);
    assert!(folded.memory.counts().counts().contains(&2.0));
    bench.denoiser.reset(MemoryResetCause::Seek);
    assert_restart_bit_exact(&mut bench, 3, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Restarted(RestartReason::Requested(MemoryResetCause::Seek))
    );
    support::assert_no_validation_errors(&bench.context);
}

#[test]
fn unknown_or_unreliable_motion_never_folds_unaligned_memory() {
    let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F32, 16.0) else {
        return;
    };
    assert_restart_bit_exact(&mut bench, 10, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    fold_frame(&mut bench, 11);
    for reason in [
        NoMotionReason::TooLarge {
            center_shift: PixelDistance(90.0),
        },
        NoMotionReason::DifferentStream,
    ] {
        assert_restart_bit_exact(
            &mut bench,
            12,
            thresholds(noise_model()),
            FrameAlignment::Unavailable(reason.clone()),
        );
        assert_eq!(
            bench.denoiser.last_outcome(),
            &TemporalOutcome::Restarted(RestartReason::MotionUnavailable(reason))
        );
        // Следующий совмещённый кадр складывается с памятью, начатой на кадре без движения, а не со старой.
        let next = fold_frame(&mut bench, 13);
        assert!(next.memory.counts().counts().iter().all(|count| *count <= 2.0));
    }
}

/// Совмещение с ожидаемой ошибкой `pixels` (чистый нулевой сдвиг).
fn uncertain_alignment(pixels: f64) -> FrameAlignment {
    match support::shift(0.0, 0.0) {
        FrameAlignment::Aligned { transform, .. } => FrameAlignment::Aligned {
            transform,
            expected_error: PixelDistance(pixels),
        },
        other => panic!("сдвиг стенда — всегда совмещение: {other:?}"),
    }
}

#[test]
fn an_answer_less_certain_than_the_tolerance_restarts_memory_and_the_tolerance_comes_from_the_params() {
    let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F16, 16.0) else {
        return;
    };
    assert_restart_bit_exact(&mut bench, 40, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    fold_frame(&mut bench, 41);
    // Ошибка 2 px при допуске по умолчанию (0.5 px): кадр не складывается, выход — вход.
    assert_restart_bit_exact(&mut bench, 42, thresholds(noise_model()), uncertain_alignment(2.0));
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Restarted(RestartReason::MotionUnreliable {
            expected_error: PixelDistance(2.0),
            tolerance: AlignmentTolerance::DEFAULT,
        })
    );
    // Тот же ответ при допуске 3 px (через общие параметры слоя) складывается с памятью.
    let tolerant = denoise_model::TemporalParams {
        alignment_tolerance: AlignmentTolerance::new(3.0).unwrap(),
        ..bench.params
    };
    bench.denoiser.set_params(tolerant);
    bench.params = tolerant;
    let values = static_frame(&bench, 43);
    let facts = bench.facts(thresholds(noise_model()), uncertain_alignment(2.0), exposure(100));
    let folded = bench.run_gpu(&values, &facts).unwrap();
    assert!(matches!(bench.denoiser.last_outcome(), TemporalOutcome::Folded { .. }));
    assert!(folded.memory.counts().counts().contains(&2.0));
    support::assert_no_validation_errors(&bench.context);
}

#[test]
fn missing_noise_model_is_a_distinguishable_restart_without_an_invented_threshold() {
    let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F16, 16.0) else {
        return;
    };
    assert_restart_bit_exact(&mut bench, 20, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    fold_frame(&mut bench, 21);
    let reason = NoModelReason::ProfileAbsent;
    assert_restart_bit_exact(
        &mut bench,
        22,
        NoiseThresholds::Unavailable(reason),
        FrameAlignment::AssumedStatic,
    );
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Restarted(RestartReason::NoNoiseModel(reason))
    );
}

#[test]
fn frames_without_their_facts_are_refused_and_leave_memory_and_ledger_untouched() {
    let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F16, 16.0) else {
        return;
    };
    assert_restart_bit_exact(&mut bench, 30, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    fold_frame(&mut bench, 31);
    let folds_before = bench.denoiser.accounting().folds();
    // Факты другого кадра.
    let values = static_frame(&bench, 32);
    let mut stale = bench.facts(thresholds(noise_model()), FrameAlignment::AssumedStatic, exposure(100));
    stale.sequence.0 += 5;
    bench.denoiser.prepare_frame(&stale);
    // Путь цепочки V4: сначала `check` — отказ до команд, итог прошлого кадра не меняется, причина как тип — у
    // `refusal_for`.
    {
        use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, StreamGeneration};
        let frame = MosaicStageFrame {
            planes: MosaicStagePlanes::InPlace { mosaic: &bench.plane },
            extent: bench.extent,
            pattern: bench.pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: bench.sequence,
            meaning: &bench.meaning.meaning,
        };
        assert!(bench.denoiser.check(&frame).is_err());
        assert_eq!(
            bench.denoiser.refusal_for(&frame),
            Err(TemporalRefusal::FactsForAnotherFrame {
                prepared: bench.sequence + 5,
                frame: bench.sequence,
            })
        );
        assert!(matches!(bench.denoiser.last_outcome(), TemporalOutcome::Folded { .. }));
    }
    let error = run_without_preparing(&mut bench, &values).unwrap_err();
    assert!(error.contains("факты кадра"), "{error}");
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Refused(TemporalRefusal::FactsForAnotherFrame {
            prepared: bench.sequence + 5,
            frame: bench.sequence,
        })
    );
    // Факты не поданы вовсе (отказ израсходовал прошлые).
    run_without_preparing(&mut bench, &values).unwrap_err();
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Refused(TemporalRefusal::FactsMissing)
    );
    assert_eq!(bench.denoiser.accounting().folds(), folds_before, "учёт не спрошен");
    // Память цела: следующий кадр складывается в 3 кадра.
    let next = fold_frame(&mut bench, 33);
    assert!(next.memory.counts().counts().contains(&3.0));
}

/// Запись кадра без `prepare_frame` (факты — какие уже поданы).
fn run_without_preparing(bench: &mut Bench, values: &[f32]) -> Result<(), String> {
    let sequence = bench.sequence;
    bench.record_prepared(values, sequence).map(|_| ())
}

#[test]
fn memory_bytes_are_the_allocations_and_no_pipeline_appears_after_new() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    for (precision, history_bytes) in [(HistoryPrecision::F32, 36_864u64), (HistoryPrecision::F16, 24_576)] {
        let before = context.live_objects();
        let denoiser = TemporalDenoiser::new(
            &context,
            &TemporalDenoiserConfig {
                extent: ash::vk::Extent2D {
                    width: WIDTH,
                    height: HEIGHT,
                },
                frame_slots: 3,
                precision,
                memory_form: MemoryForm::FrameFollowing,
                variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
                params: temporal_params(16.0, HistorySampler::Bilinear),
            },
        )
        .unwrap();
        let after = context.live_objects();
        // 64×48 = 3072 отсчёта; две пары: F32 — 2·(4 + 2)·3072, F16 — 2·(2 + 2)·3072.
        let bytes = denoiser.memory_bytes();
        assert_eq!(bytes.history_planes, history_bytes, "{precision:?}");
        assert_eq!(bytes.frame_uniforms, 3 * FRAME_UNIFORM_BYTES);
        assert_eq!(bytes.total(), history_bytes + 3 * FRAME_UNIFORM_BYTES);
        // 4 плоскости памяти + 3 uniform-блока.
        assert_eq!(
            after.count(LiveObjectKind::Buffer) - before.count(LiveObjectKind::Buffer),
            7
        );
        assert_eq!(
            after.count(LiveObjectKind::Pipeline) - before.count(LiveObjectKind::Pipeline),
            PIPELINES_PER_DENOISER
        );
        // 2 начала памяти (по режиму шва) + 2 варианта × 3 способа выборки.
        assert_eq!(PIPELINES_PER_DENOISER, 8);
    }
    // Кадры со всеми способами выборки и сбросом — ни одного нового пайплайна.
    let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F16, 16.0) else {
        return;
    };
    let pipelines = bench.context.live_objects().count(LiveObjectKind::Pipeline);
    assert_restart_bit_exact(&mut bench, 40, thresholds(noise_model()), FrameAlignment::AssumedStatic);
    for sampler in [
        HistorySampler::Nearest,
        HistorySampler::Bilinear,
        HistorySampler::CatmullRom,
    ] {
        bench.denoiser.set_params(temporal_params(16.0, sampler));
        bench.params = temporal_params(16.0, sampler);
        let values = static_frame(&bench, 41);
        let facts = bench.facts(thresholds(noise_model()), shift(0.5, 0.25), exposure(100));
        bench.run_gpu(&values, &facts).unwrap();
        bench.advance();
    }
    bench.denoiser.reset(MemoryResetCause::Explicit);
    fold_frame(&mut bench, 42);
    assert_eq!(bench.context.live_objects().count(LiveObjectKind::Pipeline), pipelines);
    support::assert_no_validation_errors(&bench.context);
}

/// Слой с опытом шейдера стенда (`new_with_ablation`): под f16 создаётся с тем же числом пайплайнов, что продукт; под
/// f32 — различимый отказ `AblationError::NeedsF16` без созданных объектов (шейдеры опытов собраны только для f16).
#[test]
fn a_shader_ablation_builds_the_same_pipeline_count_for_f16_and_refuses_f32() {
    use denoise_vulkan::TemporalCreateError;
    use denoise_vulkan::ablation::{AblationError, TemporalAblation};
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let config = |precision| TemporalDenoiserConfig {
        extent: ash::vk::Extent2D {
            width: WIDTH,
            height: HEIGHT,
        },
        frame_slots: 2,
        precision,
        memory_form: MemoryForm::FrameFollowing,
        variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
        params: temporal_params(16.0, HistorySampler::Bilinear),
    };
    let before = context.live_objects();
    let refused =
        TemporalDenoiser::new_with_ablation(&context, &config(HistoryPrecision::F32), TemporalAblation::ConstantGain);
    assert!(
        matches!(
            refused,
            Err(TemporalCreateError::Ablation(AblationError::NeedsF16 {
                ablation: TemporalAblation::ConstantGain,
                precision: HistoryPrecision::F32,
            }))
        ),
        "{refused:?}"
    );
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        before.count(LiveObjectKind::Pipeline),
        "отказ — до создания пайплайнов"
    );
    let _denoiser =
        TemporalDenoiser::new_with_ablation(&context, &config(HistoryPrecision::F16), TemporalAblation::ConstantGain)
            .unwrap();
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline) - before.count(LiveObjectKind::Pipeline),
        PIPELINES_PER_DENOISER,
        "опыт не меняет число пайплайнов"
    );
}

#[test]
fn note_frame_not_submitted_rolls_back_restart_and_fold_on_both_memory_forms() {
    use denoise_model::NoiseCheckParams;
    use gpu_vulkan::error::GpuError;
    use gpu_vulkan::kit_test_support::run_one_shot_blocking;
    use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, StreamGeneration};

    for form in [MemoryForm::FrameFollowing, MemoryForm::Anchored] {
        let Some(mut bench) = Bench::default_check(WIDTH, HEIGHT, HistoryPrecision::F16, 16.0) else {
            return;
        };
        bench.denoiser = TemporalDenoiser::new(
            &bench.context,
            &TemporalDenoiserConfig {
                extent: ash::vk::Extent2D {
                    width: WIDTH,
                    height: HEIGHT,
                },
                frame_slots: 2,
                precision: HistoryPrecision::F16,
                memory_form: form,
                variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
                params: temporal_params(16.0, HistorySampler::Bilinear),
            },
        )
        .unwrap();

        let record_unsubmitted = |bench: &mut Bench, values: &[f32], facts: &denoise_vulkan::TemporalFrameFacts| {
            bench.denoiser.prepare_frame(facts);
            bench.plane.upload_blocking(&support::floats_to_bytes(values)).unwrap();
            let frame = MosaicStageFrame {
                planes: MosaicStagePlanes::InPlace { mosaic: &bench.plane },
                extent: bench.extent,
                pattern: bench.pattern,
                frame_slot: 0,
                stream: StreamGeneration(1),
                sequence: facts.sequence.0,
                meaning: &bench.meaning.meaning,
            };
            let denoiser = &mut bench.denoiser;
            let err = run_one_shot_blocking(&bench.context, |cmd| {
                denoiser.check(&frame).unwrap();
                denoiser.record(cmd, &frame).unwrap();
                Err(GpuError::InvalidState {
                    what: "отмена сабмита".to_owned(),
                })
            })
            .unwrap_err();
            assert!(err.to_string().contains("отмена сабмита"));
            bench.denoiser.release_slot_after_fence(0).unwrap();
        };

        let run_submitted = |bench: &mut Bench, values: &[f32], facts: &denoise_vulkan::TemporalFrameFacts| {
            bench.denoiser.prepare_frame(facts);
            bench.plane.upload_blocking(&support::floats_to_bytes(values)).unwrap();
            let frame = MosaicStageFrame {
                planes: MosaicStagePlanes::InPlace { mosaic: &bench.plane },
                extent: bench.extent,
                pattern: bench.pattern,
                frame_slot: 0,
                stream: StreamGeneration(1),
                sequence: facts.sequence.0,
                meaning: &bench.meaning.meaning,
            };
            let denoiser = &mut bench.denoiser;
            run_one_shot_blocking(&bench.context, |cmd| {
                denoiser.check(&frame).unwrap();
                denoiser
                    .record(cmd, &frame)
                    .map_err(|e| GpuError::InvalidState { what: e.to_string() })
            })
            .unwrap();
            bench.denoiser.release_slot_after_fence(0).unwrap();
            bench.advance();
        };

        // 1. Откат первого Restart: командный буфер записан и НЕ отправлен.
        let values1 = static_frame(&bench, 50);
        let facts1 = bench.facts(thresholds(noise_model()), FrameAlignment::AssumedStatic, exposure(100));
        record_unsubmitted(&mut bench, &values1, &facts1);
        bench.denoiser.note_frame_not_submitted();
        assert_eq!(bench.denoiser.last_outcome(), &TemporalOutcome::NoFrameYet, "{form:?}");
        assert_eq!(bench.denoiser.accounting().total_restarts(), 0, "{form:?}");

        // Следующий кадр по-прежнему начинается как Restart(FirstFrame)!
        run_submitted(&mut bench, &values1, &facts1);
        assert_eq!(
            bench.denoiser.last_outcome(),
            &TemporalOutcome::Restarted(RestartReason::FirstFrame),
            "{form:?}"
        );

        // 2. Откат Fold: второй кадр записан, но НЕ отправлен — учёт и память обязаны вернуться к состоянию кадра 1.
        let values2 = static_frame(&bench, 51);
        let facts2 = bench.facts(thresholds(noise_model()), shift(1.0, 0.0), exposure(100));
        record_unsubmitted(&mut bench, &values2, &facts2);
        bench.denoiser.note_frame_not_submitted();
        assert_eq!(
            bench.denoiser.last_outcome(),
            &TemporalOutcome::Restarted(RestartReason::FirstFrame),
            "{form:?}"
        );
        assert_eq!(bench.denoiser.accounting().total_restarts(), 1, "{form:?}");

        // Реальный второй кадр (сдвиг 0,0) складывается с первым кадром, давая счёт = 2 без порчи якоря/ping-pong.
        let values3 = static_frame(&bench, 52);
        let facts3 = bench.facts(thresholds(noise_model()), shift(0.0, 0.0), exposure(100));
        run_submitted(&mut bench, &values3, &facts3);
        assert!(
            matches!(bench.denoiser.last_outcome(), TemporalOutcome::Folded { .. }),
            "{form:?}"
        );
        match form {
            MemoryForm::FrameFollowing => {
                let mem = bench.read_memory();
                assert!(mem.counts().counts().contains(&2.0));
            }
            MemoryForm::Anchored => {
                let counts = bench.denoiser.latest_frame_counts().unwrap();
                let bytes = counts
                    .read_bytes_blocking(gpu_vulkan::storage_image::StorageImagePreviousUse::SampledRead(
                        gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage::Compute,
                    ))
                    .unwrap();
                // В ByteCount Anchored: frames = 0.5 + 0.5 * q, значит q == 3 отвечает 2.0 кадрам.
                assert!(bytes.iter().any(|&b| (b & 0x7f) == 3), "bytes[..8]={:?}", &bytes[..8]);
            }
        }
        support::assert_no_validation_errors(&bench.context);
    }
}
