//! Жизненный цикл кандидата 2 (режим шва «чтение соседей»): начало и сброс памяти — выход = вход бит-в-бит в ДРУГОМ
//! буфере, отказы раскладки, смена варианта между кадрами, байты GPU и пайплайны.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use denoise_model::{
    ClampParams, FrameAlignment, HistorySampler, MemoryResetCause, NoiseCheckParams, RestartReason, TemporalVariant,
};
use denoise_vulkan::{
    HistoryPrecision, MemoryForm, TemporalDenoiser, TemporalDenoiserConfig, TemporalOutcome, TemporalRefusal,
};
use gpu_vulkan::live_objects::LiveObjectKind;
use isp_model::cfa::BayerPattern;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes};
use support::{Bench, StageCall, exposure, noise_model, shift, temporal_params, thresholds};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn clamp() -> TemporalVariant {
    TemporalVariant::NeighbourhoodClamp(ClampParams::default())
}

fn bench(precision: HistoryPrecision) -> Option<Bench> {
    Bench::new(
        WIDTH,
        HEIGHT,
        BayerPattern::GBRG,
        precision,
        clamp(),
        temporal_params(16.0, HistorySampler::Bilinear),
    )
}

fn static_frame(bench: &Bench, seed: u64) -> Vec<f32> {
    bench.noisy_frame(&noise_model(), seed, |x, _| if x < 8 { 0.001 } else { 0.3 })
}

/// Кадр начала памяти: выход (буфер, заранее залитый не-числом) — вход бит-в-бит, карта — 1 везде.
fn assert_restart_bit_exact(bench: &mut Bench, seed: u64) {
    let values = static_frame(bench, seed);
    let facts = bench.facts(thresholds(noise_model()), FrameAlignment::AssumedStatic, exposure(100));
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
fn clamp_reads_neighbours_and_writes_the_whole_output_including_restart_frames() {
    for precision in HistoryPrecision::ALL {
        let Some(mut bench) = bench(precision) else {
            return;
        };
        assert_eq!(bench.denoiser.access(), MosaicStageAccess::ReadNeighbours);
        assert_restart_bit_exact(&mut bench, 1);
        assert_eq!(
            bench.denoiser.last_outcome(),
            &TemporalOutcome::Restarted(RestartReason::FirstFrame)
        );
        let folded = fold_frame(&mut bench, 2);
        // Сложение записало каждый пиксель выхода (заливка не-числом не пережила кадр) и правда складывало.
        assert!(folded.output.iter().all(|value| value.is_finite()));
        let folded_twice = folded
            .memory
            .counts()
            .counts()
            .iter()
            .filter(|count| **count == 2.0)
            .count();
        assert!(
            folded_twice * 100 >= 3072 * 95,
            "сложилось в 2 кадра: {folded_twice} из 3072"
        );
        bench.denoiser.reset(MemoryResetCause::Seek);
        assert_restart_bit_exact(&mut bench, 3);
        assert_eq!(
            bench.denoiser.last_outcome(),
            &TemporalOutcome::Restarted(RestartReason::Requested(MemoryResetCause::Seek))
        );
        support::assert_no_validation_errors(&bench.context);
    }
}

/// Владелец сменил вариант после того, как разложил плоскости под прошлый режим: отказ до первой команды, учёт и
/// память не тронуты. Шаренный буфер в «чтении соседей» — свой различимый отказ.
#[test]
fn planes_laid_out_for_another_access_or_shared_are_refused_without_touching_memory() {
    let Some(mut bench) = bench(HistoryPrecision::F16) else {
        return;
    };
    assert_restart_bit_exact(&mut bench, 10);
    fold_frame(&mut bench, 11);
    let folds_before = bench.denoiser.accounting().folds();
    let values = static_frame(&bench, 12);
    let facts = bench.facts(thresholds(noise_model()), FrameAlignment::AssumedStatic, exposure(100));
    bench.denoiser.prepare_frame(&facts);
    let sequence = bench.sequence;
    let error = bench
        .record_with_access(&values, sequence, MosaicStageAccess::InPlace, StageCall::RecordOnly)
        .unwrap_err();
    assert!(error.contains("режим"), "{error}");
    assert_eq!(
        bench.denoiser.last_outcome(),
        &TemporalOutcome::Refused(TemporalRefusal::WrongPlaneLayout)
    );
    // Вход и выход — один буфер.
    bench.denoiser.prepare_frame(&facts);
    {
        let frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: &bench.plane,
                scratch: &bench.scratch,
                output: &bench.plane,
            }),
            extent: bench.extent,
            pattern: bench.pattern,
            frame_slot: 0,
            stream: isp_vulkan::quality::StreamGeneration(1),
            sequence,
            meaning: &bench.meaning.meaning,
        };
        assert!(bench.denoiser.check(&frame).is_err());
        assert_eq!(
            bench.denoiser.refusal_for(&frame),
            Err(TemporalRefusal::NeighbourPlanesShared)
        );
    }
    assert_eq!(bench.denoiser.accounting().folds(), folds_before, "учёт не спрошен");
    // Память цела: следующий кадр (с правильной раскладкой) складывается в 3 кадра.
    let next = fold_frame(&mut bench, 13);
    assert!(next.memory.counts().counts().contains(&3.0));
}

/// Смена варианта между кадрами: режим шва меняется вместе с ним, память продолжается (единицы одни), ни одного
/// нового пайплайна.
#[test]
fn switching_variants_between_frames_keeps_memory_and_creates_no_pipeline() {
    let Some(mut bench) = bench(HistoryPrecision::F32) else {
        return;
    };
    let pipelines = bench.context.live_objects().count(LiveObjectKind::Pipeline);
    assert_restart_bit_exact(&mut bench, 20);
    fold_frame(&mut bench, 21);
    let noise_check = TemporalVariant::NoiseModelCheck(NoiseCheckParams::default());
    for (frame, variant) in [noise_check, clamp(), noise_check].into_iter().enumerate() {
        bench.denoiser.set_variant(variant);
        bench.variant = variant;
        let expected = match variant {
            TemporalVariant::NoiseModelCheck(_) => MosaicStageAccess::InPlace,
            TemporalVariant::NeighbourhoodClamp(_) => MosaicStageAccess::ReadNeighbours,
        };
        assert_eq!(bench.denoiser.access(), expected);
        let result = fold_frame(&mut bench, 22 + frame as u64);
        assert!(matches!(bench.denoiser.last_outcome(), TemporalOutcome::Folded { .. }));
        let frames = 3.0 + frame as f32;
        let full = result
            .memory
            .counts()
            .counts()
            .iter()
            .filter(|count| **count == frames)
            .count();
        assert!(full > 2500, "{variant:?}: {full} отсчётов с {frames} кадрами");
    }
    assert_eq!(bench.denoiser.accounting().total_restarts(), 1);
    assert_eq!(bench.context.live_objects().count(LiveObjectKind::Pipeline), pipelines);
    support::assert_no_validation_errors(&bench.context);
}

/// Байты GPU слоя не зависят от варианта: плоскости «чтения соседей» (вход, черновик) — у цепочки V4, окрестность
/// кандидат 2 читает прямо из входа.
#[test]
fn memory_bytes_do_not_depend_on_the_variant() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    for precision in HistoryPrecision::ALL {
        let mut measured = Vec::new();
        for variant in [TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()), clamp()] {
            let before = context.live_objects();
            let denoiser = TemporalDenoiser::new(
                &context,
                &TemporalDenoiserConfig {
                    extent: ash::vk::Extent2D {
                        width: WIDTH,
                        height: HEIGHT,
                    },
                    frame_slots: 2,
                    precision,
                    memory_form: MemoryForm::FrameFollowing,
                    variant,
                    params: temporal_params(16.0, HistorySampler::Bilinear),
                },
            )
            .unwrap();
            let buffers = context.live_objects().count(LiveObjectKind::Buffer) - before.count(LiveObjectKind::Buffer);
            measured.push((denoiser.memory_bytes(), buffers));
        }
        assert_eq!(measured[0], measured[1], "{precision:?}");
        // 4 плоскости памяти + 2 uniform-блока.
        assert_eq!(measured[0].1, 6);
    }
}
