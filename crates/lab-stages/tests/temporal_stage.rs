//! Стадии временного слоя на настоящем GPU (RADV, полная validation) через цепочку стенда (`StageChain`) над
//! нормированной плоскостью переднего прохода — тот же путь, что у вида видоискателя стенда.
//!
//! Итоги, которые проверяются (плоскость читается после кадра — это то, что получит следующий проход):
//! * на движущейся серии с известным шумом и точными ответами «модуля движения» кадр складывается (исход «сложен»,
//!   память растёт), шум против чистой сцены падает, среднее не сдвигается; карта накопления растёт к числу кадров;
//! * перемотка: первый кадр после неё — исход «начата заново (перемотка)», плоскость бит в бит как без стадии, карта = 1;
//! * ISO вне таблицы шума: ни одного сложения, исход называет причину, плоскость бит в бит как без стадии;
//! * пробел факта (таблица шума не загрузилась): исход называет пробел словами, сложений нет.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use std::time::Duration;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use camera_motion::{
    FrameMotion, ImageCheck, MotionAnswer, MotionProvenance, PixelDistance, StreamEpoch, StreamKey, TargetToReference,
};
use denoise_model::{MemoryResetCause, RestartReason};
use denoise_vulkan::layout::decode_counts;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::saturation::HostRawFrame;
use isp_model::params::IspParams;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageSlot, NeighbourStagePlanes, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig, StreamGeneration,
};
use isp_vulkan::saturation::{
    Raw10Frame, SensorNoiseLevels, SequenceConfig, SequenceExposure, SequenceNoise, SequenceScene, synthesize_sequence,
};
use lab_stages::stages::temporal::common_knobs::ALIGNMENT;
use lab_stages::stages::temporal::{clamp, noise_check};
use lab_stages::{
    MemoryReset, MotionReply, PassportExposure, PlaneOrigin, SettingsSet, StageActivity, StageChain, StageFrameFacts,
    StageFrameOutcome, StageGpuSetup, StageId, StageMemoryState, StageMotion, StageNoise, StageRegistry, StageRestart,
};
use noise_model::{ChannelNoise, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};
use support::{assert_no_validation_errors, gpu_context_or_skip, params};

/// Размер кадра: достаточно отсчётов для статистики шума, мало для времени теста.
const WIDTH: u32 = 128;
const HEIGHT: u32 = 96;
/// Кадров серии (меньше предела накопления по умолчанию — 16, чтобы карта росла на каждом кадре).
const FRAMES: usize = 12;
/// Поля у края кадра, где после сдвига памяти нет: в статистику не входят.
const BORDER: u32 = 6;

fn extent() -> vk::Extent2D {
    vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    }
}

/// Как движется камера серии.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CameraPath {
    /// Стоит (штатив).
    Still,
    /// Идёт по кругу радиуса 1 px: шаг ≈ 0,5 px — дробный сдвиг между каждой парой кадров.
    Circle,
}

impl CameraPath {
    fn radius_px(self) -> f32 {
        match self {
            Self::Still => 0.0,
            Self::Circle => 1.0,
        }
    }
}

fn sequence(path: CameraPath, noise: SequenceNoise) -> Vec<Raw10Frame> {
    synthesize_sequence(&sequence_config(path, noise), PixelSize::new(WIDTH, HEIGHT), 0).unwrap()
}

fn sequence_config(path: CameraPath, noise: SequenceNoise) -> SequenceConfig {
    SequenceConfig {
        frames: FRAMES,
        scene: SequenceScene::Natural { seed: 3 },
        path_radius_px: path.radius_px(),
        exposure: SequenceExposure::Constant,
        noise,
        noise_seed: 0x05_7E57,
    }
}

/// Модель шума кадров серии в нормированных единицах (та же, с какой синтезирован шум).
fn sequence_noise_model() -> NoiseModelOutcome {
    let facts = SensorNoiseLevels::DEFAULT.in_normalized_units();
    let channel = ChannelNoise {
        shot: f64::from(facts.shot_variance_per_unit),
        read: f64::from(facts.read_variance),
    };
    NoiseModelOutcome::Ready {
        model: NoiseModel::from_channels([channel; 4]).unwrap(),
        provenance: NoiseModelProvenance::PhoneProfile,
    }
}

/// Точный ответ «модуля движения» для кадра `frame`: точка кадра `frame` была в прошлом кадре на разность сдвигов.
fn exact_motion(path: CameraPath, frame: usize) -> MotionAnswer {
    let config = sequence_config(path, SequenceNoise::Off);
    let (now, before) = (config.offset_of(frame), config.offset_of(frame - 1));
    MotionAnswer::Ready(FrameMotion {
        transform: TargetToReference {
            matrix: [
                [1.0, 0.0, f64::from(now.dx - before.dx)],
                [0.0, 1.0, f64::from(now.dy - before.dy)],
                [0.0, 0.0, 1.0],
            ],
        },
        provenance: MotionProvenance::Gyro,
        expected_error: PixelDistance(0.05),
        image: ImageCheck::NotProvided,
        gyro_disagreement: None,
    })
}

/// Точный прямой ответ к кадру-якорю (кадр 0) для опорной памяти (`MemoryForm::Anchored`).
fn exact_anchor_motion(path: CameraPath, frame: usize) -> MotionAnswer {
    let config = sequence_config(path, SequenceNoise::Off);
    let (now, anchor) = (config.offset_of(frame), config.offset_of(0));
    MotionAnswer::Ready(FrameMotion {
        transform: TargetToReference {
            matrix: [
                [1.0, 0.0, f64::from(now.dx - anchor.dx)],
                [0.0, 1.0, f64::from(now.dy - anchor.dy)],
                [0.0, 0.0, 1.0],
            ],
        },
        provenance: MotionProvenance::Gyro,
        expected_error: PixelDistance(0.05),
        image: ImageCheck::NotProvided,
        gyro_disagreement: None,
    })
}

/// Набор с одной включённой временной стадией: «gyro» — совмещение по «модулю движения» (точные ответы подаёт тест),
/// «tripod» — допущение неподвижности.
fn stage_set(stage: StageId, alignment: &str) -> SettingsSet {
    let mut set = SettingsSet::defaults(&StageRegistry::builtin());
    set.set_activity(stage, StageActivity::Enabled).unwrap();
    set.set_choice(stage, ALIGNMENT.id, alignment).unwrap();
    set
}

/// Передний проход (с запасом под «чтение соседей») и цепочка стенда с одной включённой временной стадией.
struct TemporalBench {
    context: GpuContext,
    front: NormalizedPlaneFrontPass,
    chain: StageChain,
    params: IspParams,
    stream: StreamKey,
    stage: StageId,
}

/// Что подать стадии как модель шума.
#[derive(Clone, Copy)]
enum NoiseFact {
    Model(NoiseModelOutcome),
    SourceMissing(&'static str),
}

impl TemporalBench {
    fn new(context: &GpuContext, stage: StageId, alignment: &str) -> Self {
        let config = NormalizedPlaneFrontPassConfig {
            frame_slots: 1,
            neighbour_stage_planes: NeighbourStagePlanes::Reserved,
            ..NormalizedPlaneFrontPassConfig::default()
        };
        let mut chain = StageChain::new(
            &StageGpuSetup {
                context,
                extent: extent(),
                frame_slots: 1,
            },
            &StageRegistry::builtin(),
        )
        .unwrap();
        chain.apply(&stage_set(stage, alignment));
        Self {
            context: context.clone(),
            front: NormalizedPlaneFrontPass::new(context, extent(), &config).unwrap(),
            chain,
            params: params(),
            stream: StreamKey {
                camera: CameraId::new("0").unwrap(),
                epoch: StreamEpoch(1),
            },
            stage,
        }
    }

    /// Кадр через передний проход со стадией (факты — до записи) или без неё. Плоскость после кадра.
    fn run_with_anchor(
        &mut self,
        raw: &Raw10Frame,
        sequence: u64,
        noise: Option<NoiseFact>,
        motion: Option<&MotionAnswer>,
        anchor_motion: Option<&MotionAnswer>,
    ) -> Vec<f32> {
        if let Some(noise) = noise {
            let gyro = match motion {
                Some(answer) => MotionReply::Answered(answer),
                None => MotionReply::Unavailable("прошлого кадра нет"),
            };
            let anchor_gyro = match anchor_motion.or(motion) {
                Some(answer) => MotionReply::Answered(answer),
                None => MotionReply::Unavailable("кадра-якоря нет"),
            };
            let stage_noise = match noise {
                NoiseFact::Model(outcome) => StageNoise::Resolved(outcome),
                NoiseFact::SourceMissing(reason) => StageNoise::SourceUnavailable(reason),
            };
            let facts = StageFrameFacts {
                stream: &self.stream,
                sequence: FrameSequence(sequence),
                exposure: PassportExposure {
                    exposure_time: Some(Duration::from_millis(10)),
                    iso: Some(800),
                },
                noise: stage_noise,
                motion: StageMotion {
                    gyro,
                    gyro_and_image: MotionReply::NotRequested,
                    anchor_gyro,
                    anchor_gyro_and_image: MotionReply::NotRequested,
                },
                plane_origin: PlaneOrigin { left: 0, top: 0 },
            };
            self.chain.prepare_frame(&facts);
        }
        let host = HostRawFrame::new(&self.context, raw.width, raw.height, raw.row_stride_bytes, &raw.bytes).unwrap();
        let source = host.source();
        let input = NormalizedPlaneFrontInput {
            source: &source,
            params: &self.params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            stream: StreamGeneration(1),
            sequence,
        };
        let context = self.context.clone();
        let front = &mut self.front;
        let chain = &mut self.chain;
        let with_stage = noise.is_some();
        run_one_shot_blocking(&context, |command_buffer| {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            let slot = if with_stage {
                chain.slot()
            } else {
                MosaicStageSlot::Empty
            };
            front
                .record_with_mosaic_stage(command_buffer, 0, &input, slot)
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: error.to_string(),
                })?;
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        self.front.release_slot_after_fence(0).unwrap();
        self.chain.release_slot_after_fence(0).unwrap();
        floats(
            &self
                .front
                .plane_for_next_pass()
                .unwrap()
                .buffer()
                .read_back_blocking()
                .unwrap(),
        )
    }

    fn run(
        &mut self,
        raw: &Raw10Frame,
        sequence: u64,
        noise: Option<NoiseFact>,
        motion: Option<&MotionAnswer>,
    ) -> Vec<f32> {
        self.run_with_anchor(raw, sequence, noise, motion, None)
    }

    fn outcome(&self) -> StageFrameOutcome {
        let outcomes = self.chain.frame_outcomes();
        assert_eq!(outcomes.len(), 1, "включена одна стадия");
        assert_eq!(outcomes[0].0, self.stage);
        outcomes[0].1.clone()
    }

    fn memory(&self) -> StageMemoryState {
        self.chain
            .memory_states()
            .into_iter()
            .find(|(stage, _)| *stage == self.stage)
            .map(|(_, state)| state)
            .unwrap()
    }

    /// Карта накопления последнего кадра: число кадров по отсчётам (для `ByteImage` 2×2 ячейки
    /// разворачиваются на 4 отсчёта плоскости, чтобы тесты работали одинаково для обеих форм памяти).
    fn counts(&self) -> Vec<f32> {
        let (stage, map) = self.chain.count_map().expect("у временной стадии есть карта");
        assert_eq!(stage, self.stage);
        assert_eq!(map.extent, extent());
        assert_eq!(map.limit_frames, 16.0, "предел по умолчанию");
        read_count_map_frames(&map)
    }
}

fn read_count_map_frames(map: &lab_stages::StageCountMap<'_>) -> Vec<f32> {
    match map.storage {
        lab_stages::StageCountStorage::HalfFloatBuffer(buf) => decode_counts(&buf.read_back_blocking().unwrap())
            .into_iter()
            .map(|sample| sample.frames)
            .collect(),
        lab_stages::StageCountStorage::ByteImage { image, cell_extent } => {
            let bytes = image
                .read_bytes_blocking(gpu_vulkan::storage_image::StorageImagePreviousUse::SampledRead(
                    gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage::Compute,
                ))
                .unwrap();
            let w = map.extent.width as usize;
            let h = map.extent.height as usize;
            let cw = cell_extent.width as usize;
            let mut out = vec![0.0_f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let b = bytes[(y / 2) * cw + (x / 2)];
                    out[y * w + x] = denoise_model::anchored::ByteCount::decode(b).frames;
                }
            }
            out
        }
    }
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|word| f32::from_ne_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

/// Значения внутренней области (без полей у края).
fn interior(plane: &[f32]) -> Vec<f32> {
    (BORDER..HEIGHT - BORDER)
        .flat_map(|y| (BORDER..WIDTH - BORDER).map(move |x| (x, y)))
        .map(|(x, y)| plane[(y * WIDTH + x) as usize])
        .collect()
}

/// Среднеквадратичное и среднее отличие `plane` от чистой сцены во внутренней области.
fn error_against(plane: &[f32], clean: &[f32]) -> (f64, f64) {
    let differences: Vec<f64> = interior(plane)
        .iter()
        .zip(interior(clean))
        .map(|(value, reference)| f64::from(*value) - f64::from(reference))
        .collect();
    let count = differences.len() as f64;
    let mean = differences.iter().sum::<f64>() / count;
    let rms = (differences
        .iter()
        .map(|difference| difference * difference)
        .sum::<f64>()
        / count)
        .sqrt();
    (rms, mean)
}

fn bits(plane: &[f32]) -> Vec<u32> {
    plane.iter().map(|value| value.to_bits()).collect()
}

fn median(values: &mut [f32]) -> f32 {
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

/// Чего ждать от сценария сложения.
struct FoldExpectation {
    path: CameraPath,
    /// Ручка совмещения.
    alignment: &'static str,
    /// Наибольшее отношение шума после серии к шуму одного кадра.
    max_noise_ratio: f64,
    /// Наименьшая медиана карты накопления внутри кадра.
    min_median_count: f32,
}

/// Общий сценарий для кандидата: складывание серии, затем перемотка.
fn folds_and_restarts_on_seek(stage: StageId, expectation: &FoldExpectation) {
    let Some(context) = gpu_context_or_skip() else { return };
    let path = expectation.path;
    let noisy = sequence(path, SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT));
    let clean = sequence(path, SequenceNoise::Off);
    let mut bench = TemporalBench::new(&context, stage, expectation.alignment);
    let model = NoiseFact::Model(sequence_noise_model());
    let demands = bench.chain.motion_demands();
    assert_eq!(
        demands.gyro || demands.anchor_gyro,
        expectation.alignment == "gyro",
        "ответ по гироскопу нужен только при ручке «гироскоп»"
    );

    // Эталоны без стадии: чистая сцена и шумный кадр как есть (тот же передний проход).
    let last = FRAMES - 1;
    let clean_last = bench.run(&clean[last], 1000, None, None);
    let noisy_last = bench.run(&noisy[last], 1001, None, None);
    let (single_rms, _) = error_against(&noisy_last, &clean_last);

    let mut output = Vec::new();
    for (frame, raw) in noisy.iter().enumerate() {
        let motion = (frame > 0).then(|| exact_motion(path, frame));
        let anchor_motion = (frame > 0).then(|| exact_anchor_motion(path, frame));
        output = bench.run_with_anchor(
            raw,
            frame as u64 + 1,
            Some(model),
            motion.as_ref(),
            anchor_motion.as_ref(),
        );
        let outcome = bench.outcome();
        if frame == 0 {
            assert_eq!(
                outcome,
                StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::FirstFrame))
            );
        } else {
            assert_eq!(outcome, StageFrameOutcome::Folded { skipped_frames: 0 }, "кадр {frame}");
        }
    }
    assert_eq!(bench.memory(), StageMemoryState::Holding { frames: FRAMES as u64 });
    let (folded_rms, folded_mean) = error_against(&output, &clean_last);
    let mut counts = interior(&bench.counts());
    let typical = median(&mut counts);
    eprintln!(
        "{stage} {path:?}: шум одного кадра {single_rms:.5}, после {FRAMES} кадров {folded_rms:.5}, сдвиг среднего \
         {folded_mean:.6}, медиана карты {typical}"
    );
    // Шум против чистой сцены упал (на месте при честном среднем — в √12 ≈ 3,5 раза; на ходу меньше: текстура сцены
    // мельче шага сетки своего цвета, перенос памяти на полпикселя её не повторяет и часть памяти отбрасывается), а
    // среднее не сдвинулось (инвариант 1).
    assert!(
        folded_rms < expectation.max_noise_ratio * single_rms,
        "{folded_rms} против {single_rms}"
    );
    assert!(folded_mean.abs() < 0.1 * single_rms, "сдвиг среднего {folded_mean}");
    assert!(
        typical >= expectation.min_median_count,
        "карта накопления внутри кадра: медиана {typical}"
    );

    // Перемотка: память начинается заново, кадр равен кадру без стадии бит в бит, карта — один кадр.
    bench.chain.reset_memory(MemoryReset::Seek);
    assert_eq!(bench.memory(), StageMemoryState::Empty);
    let after_seek = bench.run(&noisy[3], 500, Some(model), Some(&exact_motion(path, 3)));
    assert_eq!(
        bench.outcome(),
        StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::Requested(MemoryResetCause::Seek)))
    );
    assert_eq!(bench.memory(), StageMemoryState::Holding { frames: 1 });
    assert!(
        bench.counts().iter().all(|count| *count == 1.0),
        "после перемотки карта = 1"
    );
    let plain = bench.run(&noisy[3], 501, None, None);
    assert_eq!(bits(&after_seek), bits(&plain), "начало памяти: выход = вход бит в бит");
    assert_no_validation_errors(&context);
}

/// Камера на месте, «штатив»: шум падает близко к √N, карта почти везде = числу кадров.
const STILL: FoldExpectation = FoldExpectation {
    path: CameraPath::Still,
    alignment: "tripod",
    max_noise_ratio: 0.4,
    min_median_count: 10.0,
};

/// Камера идёт по кругу, совмещение по ответам «модуля движения»: складывается каждый кадр, шум падает.
const MOVING: FoldExpectation = FoldExpectation {
    path: CameraPath::Circle,
    alignment: "gyro",
    max_noise_ratio: 0.75,
    min_median_count: 3.0,
};

#[test]
fn noise_check_folds_a_still_series_close_to_root_n() {
    folds_and_restarts_on_seek(noise_check::STAGE.id, &STILL);
}

#[test]
fn clamp_folds_a_still_series_close_to_root_n() {
    folds_and_restarts_on_seek(clamp::STAGE.id, &STILL);
}

#[test]
fn noise_check_folds_a_moving_series_and_restarts_on_seek() {
    folds_and_restarts_on_seek(noise_check::STAGE.id, &MOVING);
}

#[test]
fn clamp_folds_a_moving_series_and_restarts_on_seek() {
    folds_and_restarts_on_seek(clamp::STAGE.id, &MOVING);
}

#[test]
fn iso_outside_the_table_never_folds_and_names_the_reason() {
    let Some(context) = gpu_context_or_skip() else { return };
    let noisy = sequence(CameraPath::Circle, SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT));
    let mut bench = TemporalBench::new(&context, noise_check::STAGE.id, "gyro");
    let outside = NoiseFact::Model(NoiseModelOutcome::Unavailable(NoModelReason::IsoOutsideTable {
        min: 100,
        max: 6400,
    }));
    for (frame, raw) in noisy.iter().enumerate().take(4) {
        let motion = (frame > 0).then(|| exact_motion(CameraPath::Circle, frame));
        let output = bench.run(raw, frame as u64 + 1, Some(outside), motion.as_ref());
        if frame > 0 {
            assert_eq!(
                bench.outcome(),
                StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::NoNoiseModel(
                    NoModelReason::IsoOutsideTable { min: 100, max: 6400 }
                )))
            );
        }
        let plain = bench.run(raw, frame as u64 + 100, None, None);
        assert_eq!(
            bits(&output),
            bits(&plain),
            "кадр {frame}: без модели шума слой не трогает кадр"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn a_missing_noise_source_is_named_as_a_gap_and_nothing_folds() {
    let Some(context) = gpu_context_or_skip() else { return };
    let noisy = sequence(CameraPath::Circle, SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT));
    let mut bench = TemporalBench::new(&context, clamp::STAGE.id, "gyro");
    let missing = NoiseFact::SourceMissing("таблица шума не загрузилась");
    for (frame, raw) in noisy.iter().enumerate().take(3) {
        let motion = (frame > 0).then(|| exact_motion(CameraPath::Circle, frame));
        bench.run(raw, frame as u64 + 1, Some(missing), motion.as_ref());
        if frame > 0 {
            assert_eq!(
                bench.outcome(),
                StageFrameOutcome::Restarted(StageRestart::FactsGap(
                    "нет модели шума — таблица шума не загрузилась".to_owned()
                ))
            );
            assert_eq!(bench.memory(), StageMemoryState::Holding { frames: 1 });
        }
    }
    assert_no_validation_errors(&context);
}

/// Ручки доходят до слоя через набор настроек и цепочку (`SettingsSet` → `StageChain::apply` → `set_variant` /
/// `set_params`): сила 0 — кадр складывается, но выход равен входу бит в бит; предел 4 — карта не выше 4 кадров.
#[test]
fn knobs_reach_the_layer_through_the_settings_set_and_the_chain() {
    let Some(context) = gpu_context_or_skip() else { return };
    let noisy = sequence(CameraPath::Still, SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT));
    let model = NoiseFact::Model(sequence_noise_model());
    for stage in [noise_check::STAGE.id, clamp::STAGE.id] {
        let mut bench = TemporalBench::new(&context, stage, "tripod");
        let mut weak = stage_set(stage, "tripod");
        weak.set_knob(stage, lab_stages::KnobId("strength"), 0.0).unwrap();
        bench.chain.apply(&weak);
        for (frame, raw) in noisy.iter().enumerate().take(3) {
            let output = bench.run(raw, frame as u64 + 1, Some(model), None);
            let plain = bench.run(raw, frame as u64 + 100, None, None);
            if frame > 0 {
                assert_eq!(bench.outcome(), StageFrameOutcome::Folded { skipped_frames: 0 });
            }
            assert_eq!(
                bits(&output),
                bits(&plain),
                "{stage}, кадр {frame}: сила 0 — выход = вход"
            );
        }

        let mut bench = TemporalBench::new(&context, stage, "tripod");
        let mut short = stage_set(stage, "tripod");
        short
            .set_knob(
                stage,
                lab_stages::stages::temporal::common_knobs::ACCUMULATION_LIMIT.id,
                4.0,
            )
            .unwrap();
        bench.chain.apply(&short);
        for (frame, raw) in noisy.iter().enumerate().take(8) {
            bench.run(raw, frame as u64 + 1, Some(model), None);
        }
        let (_, map) = bench.chain.count_map().unwrap();
        assert_eq!(map.limit_frames, 4.0, "{stage}");
        let counts: Vec<f32> = read_count_map_frames(&map);
        let highest = counts.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            (3.9..=4.0).contains(&highest),
            "{stage}: предел 4, а карта до {highest}"
        );
    }
    assert_no_validation_errors(&context);
}

/// Пропуск записи (номер кадра прыгнул) переносится и называется (DN29), смена эпохи потока начинает память заново
/// и выдаёт кадр как есть.
#[test]
fn a_recorded_gap_folds_and_is_named_while_a_new_stream_restarts() {
    let Some(context) = gpu_context_or_skip() else { return };
    let noisy = sequence(CameraPath::Still, SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT));
    let model = NoiseFact::Model(sequence_noise_model());
    let mut bench = TemporalBench::new(&context, noise_check::STAGE.id, "tripod");
    bench.run(&noisy[0], 10, Some(model), None);
    bench.run(&noisy[1], 13, Some(model), None);
    assert_eq!(bench.outcome(), StageFrameOutcome::Folded { skipped_frames: 2 });
    assert_eq!(bench.memory(), StageMemoryState::Holding { frames: 2 });
    bench.stream.epoch = StreamEpoch(2);
    let restarted = bench.run(&noisy[2], 14, Some(model), None);
    assert_eq!(
        bench.outcome(),
        StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::StreamChanged))
    );
    let plain = bench.run(&noisy[2], 15, None, None);
    assert_eq!(bits(&restarted), bits(&plain), "новый поток: выход = вход бит в бит");
    assert_no_validation_errors(&context);
}
