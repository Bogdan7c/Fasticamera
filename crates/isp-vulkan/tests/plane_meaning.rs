//! Смысл плоскости мозаики на GPU (RADV, полная validation): стадия-пробник в шве обоих писателей (передний проход
//! `NormalizedPlaneFrontPass` и цепочка V4) получает смысл, а функции заголовка `mosaic_plane_meaning.glsl` дают для
//! каждого отсчёта те же усиление, уровень обрезки и признаки, что эталон CPU `isp-model`.
//!
//! Кадр: полезная область 64×48 со смещением (4, 2) в буфере 72×56 (координаты плоскости ≠ координатам кадра),
//! крутая несимметричная карта виньетирования (усиления 1…≈4), сцена с пересветом сенсора и полосой выше белого после
//! карты, все четыре раскладки CFA, прежняя основа (обрезка по 1,0) и AgX (свой белый точки).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod plane_meaning_support;
mod plane_support;
mod viewfinder_support;

use std::sync::Arc;

use camera_contract::geometry::{PixelRect, PixelSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::frame_sink::{FrameSink, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use isp_model::cfa::{BayerPattern, RgbChannel};
use isp_model::demosaic::DemosaicMethod;
use isp_model::lens_shading::{CropInValidArea, LensShadingGainMap, LensShadingSampling, LensShadingSkipReason};
use isp_model::params::IspParams;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::{ToneBase, WhitePolicy};
use isp_model::white_level::WhiteLevelField;
use isp_vulkan::plane_meaning::{PlaneClipPolicy, PlaneLensShading, PlaneMeaningFacts};
use isp_vulkan::quality::{
    HeadroomRecordOutcome, MosaicStage, MosaicStageSlot, NeighbourStagePlanes, NormalizedPlaneFrontInput,
    NormalizedPlaneFrontPass, NormalizedPlaneFrontPassConfig, QualityError, QualityOutputFormat, StreamGeneration,
    TemporalDenoiseConfig, VideoFrameInput, VideoHeadroomConfig, VideoHeadroomWorkload,
};
use lens_shading_support::{skipped, with_map};
use plane_meaning_support::{MeaningProbe, NeighbourReaderStub, ProbedSample};
use plane_support::{cpu_plane, cpu_plane_cell_centre, extent_of, read_plane};
use viewfinder_support::{
    GpuSource, ParamsSpec, RawFrame, SourceLayout, assert_no_validation_errors, gpu_context_or_skip,
};

/// Полезная область 64×48 со смещением (4, 2) в буфере 72×56.
const VALID_AREA: PixelRect = PixelRect {
    left: 4,
    top: 2,
    size: PixelSize::new(64, 48),
};
const FRAME_WIDTH: u32 = 72;
const FRAME_HEIGHT: u32 = 56;
const PATTERNS: [BayerPattern; 4] = [
    BayerPattern::RGGB,
    BayerPattern::GRBG,
    BayerPattern::GBRG,
    BayerPattern::BGGR,
];
/// Допуск `v / g` против `linear`: уровни умножали дважды `(linear · s) · wb`, а `g = s · wb` — одно умножение, плюс
/// деление: до 3 округлений f32 (≈ 3 · 2⁻²⁴ относительных), берём 4 ULP.
const RECONSTRUCTION_RELATIVE_TOLERANCE: f32 = 4.0 * f32::EPSILON / 2.0;

fn valid_area() -> ValidArea {
    ValidArea {
        left: VALID_AREA.left,
        top: VALID_AREA.top,
        width: VALID_AREA.size.width,
        height: VALID_AREA.size.height,
    }
}

/// Крутая карта 7×5: у каналов разный размах (до ≈ 4 в «синем» углу), перекрёстный член по осям.
fn steep_map() -> Arc<LensShadingGainMap> {
    let (columns, rows) = (7_u32, 5_u32);
    let points = (0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| {
                let horizontal = column as f32 / (columns - 1) as f32;
                let vertical = row as f32 / (rows - 1) as f32;
                let mut gains = [1.0_f32; 4];
                for (channel, gain) in gains.iter_mut().enumerate() {
                    let strength = 0.8 + 0.5 * channel as f32;
                    *gain = 1.0 + strength * (horizontal * horizontal + 0.6 * vertical + 0.4 * horizontal * vertical);
                }
                gains
            })
        })
        .collect();
    Arc::new(LensShadingGainMap::new(columns, rows, points).unwrap())
}

/// Сцена: градиент с шашечками, яркая полоса справа (выше белого после карты) и пересвет сенсора в углу.
fn scene(x: u32, y: u32, channel: usize) -> f64 {
    let (local_x, local_y) = (x.wrapping_sub(VALID_AREA.left), y.wrapping_sub(VALID_AREA.top));
    if local_x >= 50 && local_y >= 38 {
        return 1.3;
    }
    if local_x >= 40 {
        return 0.3 + 0.6 * f64::from(local_y % 48) / 47.0 + 0.01 * channel as f64;
    }
    let checker = f64::from((x / 3 + y / 3) % 2);
    0.02 + 0.004 * f64::from(x) + 0.003 * f64::from(y) + 0.04 * checker + 0.02 * channel as f64
}

fn params_for(pattern: BayerPattern, base: ToneBase) -> (ParamsSpec, IspParams) {
    let spec = ParamsSpec {
        pattern,
        tone_base: base,
        ..ParamsSpec::default()
    };
    // V4 считает только демозаик Quality; переднему проходу метод безразличен.
    let params = IspParams {
        demosaic: DemosaicMethod::Quality,
        ..with_map(&spec.build(), &steep_map())
    };
    (spec, params)
}

fn raw_for(spec: &ParamsSpec) -> RawFrame {
    RawFrame::from_linear(FRAME_WIDTH, FRAME_HEIGHT, spec.pattern, spec.levels(), scene)
}

/// Код цвета шейдера (0 красный, 1 зелёный, 2 синий).
fn color_code(channel: RgbChannel) -> u32 {
    match channel {
        RgbChannel::Red => 0,
        RgbChannel::Green => 1,
        RgbChannel::Blue => 2,
    }
}

/// Что стадия увидела в кадре.
struct ProbeRun {
    samples: Vec<ProbedSample>,
    facts: PlaneMeaningFacts,
}

fn run_front_pass_probe(context: &GpuContext, source: &MosaicSource, params: &IspParams) -> ProbeRun {
    let extent = extent_of(VALID_AREA);
    let mut front = NormalizedPlaneFrontPass::new(context, extent, &NormalizedPlaneFrontPassConfig::default()).unwrap();
    let mut probe = MeaningProbe::new(context, extent);
    run_one_shot_blocking(context, |command_buffer| {
        source.record_acquire_for(context, command_buffer, ConsumerStage::Compute);
        front
            .record_with_mosaic_stage(
                command_buffer,
                0,
                &front_input(source, params),
                MosaicStageSlot::Stage(&mut probe),
            )
            .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                what: format!("front: {error}"),
            })?;
        source.record_release_for(context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    front.release_slot_after_fence(0).unwrap();
    probe.release_slot_after_fence(0).unwrap();
    ProbeRun {
        samples: probe.read(),
        facts: probe.seen_facts().clone(),
    }
}

fn front_input<'a>(source: &'a MosaicSource, params: &'a IspParams) -> NormalizedPlaneFrontInput<'a> {
    NormalizedPlaneFrontInput {
        source,
        params,
        valid_area: valid_area(),
        stream: StreamGeneration(1),
        sequence: 1,
    }
}

fn run_v4_probe(context: &GpuContext, source: &MosaicSource, params: &IspParams) -> ProbeRun {
    let extent = extent_of(VALID_AREA);
    let config = VideoHeadroomConfig {
        frame_slots: 1,
        output_format: QualityOutputFormat::HalfFloat,
        temporal_denoise: TemporalDenoiseConfig {
            enabled: false,
            ..TemporalDenoiseConfig::default()
        },
        ..VideoHeadroomConfig::default()
    };
    let mut workload = VideoHeadroomWorkload::new(context, extent, &config).unwrap();
    let mut sink = OffscreenFrameSink::new(
        context,
        &OffscreenFrameSinkDesc {
            extent,
            format_policy: config.output_format.storage_policy(),
            frame_slots: 1,
            reader: ConsumerStage::Compute,
        },
    )
    .unwrap();
    let mut probe = MeaningProbe::new(context, extent);
    let input = VideoFrameInput {
        source,
        params,
        valid_area: valid_area(),
        stream: StreamGeneration(1),
        sequence: 1,
        presentation_time_ns: 0,
    };
    let mut outcome = None;
    run_one_shot_blocking(context, |command_buffer| {
        source.record_acquire_for(context, command_buffer, ConsumerStage::Compute);
        outcome = Some(
            workload
                .record_with_mosaic_stage(command_buffer, 0, &input, MosaicStageSlot::Stage(&mut probe), &mut sink)
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: format!("V4: {error}"),
                })?,
        );
        source.record_release_for(context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    assert_eq!(outcome, Some(HeadroomRecordOutcome::Recorded { history: None }));
    sink.after_submit(0).unwrap();
    workload.collect(0).unwrap();
    probe.release_slot_after_fence(0).unwrap();
    ProbeRun {
        samples: probe.read(),
        facts: probe.seen_facts().clone(),
    }
}

/// Сколько отсчётов какого рода нашлось (чтобы тест не прошёл на сцене, где нечего различать).
#[derive(Debug, Default)]
struct SampleCounts {
    sensor_saturated: usize,
    clipped_below_white: usize,
    faithful: usize,
}

/// Сверка ответов пробника с эталоном CPU (`isp-model` напрямую, не зеркалом `PlaneMeaningFacts`) для каждого отсчёта.
fn assert_probe_matches_cpu(name: &str, raw: &RawFrame, params: &IspParams, run: &ProbeRun) -> SampleCounts {
    let size = VALID_AREA.size;
    let sampling = match run.facts.lens_shading() {
        PlaneLensShading::CellCentre(_) => LensShadingSampling::PerCellCentre,
        PlaneLensShading::PerSample(_) | PlaneLensShading::NotApplied(_) => LensShadingSampling::PerSample,
    };
    let expected_plane = match sampling {
        LensShadingSampling::PerCellCentre => cpu_plane_cell_centre(raw, VALID_AREA, params),
        LensShadingSampling::PerSample => cpu_plane(raw, VALID_AREA, params),
    };
    let white_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        CropInValidArea::whole(size),
        sampling,
    );
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let mut counts = SampleCounts::default();
    assert_eq!(run.samples.len(), expected_plane.len(), "{name}");
    for y in 0..size.height {
        for x in 0..size.width {
            let index = (y * size.width + x) as usize;
            let probed = run.samples[index];
            let at = format!("{name} ({x}, {y})");
            let color = params.pattern.channel_at(x, y);
            let shading = params.lens_shading.gain_for_sample((x, y), size, color, sampling);
            let gain = shading * params.white_balance.gain(color);
            let clip = match params.white_policy {
                WhitePolicy::SensorLevel => 1.0,
                WhitePolicy::PerPoint => white_field.level_at(x, y),
            };
            // Бит в бит: та же выборка карты и те же умножения f32, что у прохода уровней и эталона.
            assert_eq!(
                probed.value.to_bits(),
                expected_plane[index].to_bits(),
                "плоскость {at}"
            );
            assert_eq!(probed.color, color_code(color), "цвет {at}");
            assert_eq!(probed.shading_gain.to_bits(), shading.to_bits(), "виньетирование {at}");
            assert_eq!(probed.sample_gain.to_bits(), gain.to_bits(), "усиление {at}");
            assert_eq!(probed.clip_level.to_bits(), clip.to_bits(), "обрезка {at}");
            assert!(probed.shading_applied, "{at}");

            let value = probed.value;
            let clipped = value >= clip;
            assert_eq!(probed.clipped, clipped, "признак обрезки {at}");
            assert_eq!(
                probed.saturated_or_clipped,
                value >= gain.min(clip),
                "признак насыщения {at}"
            );
            // Смысл признака против сырого отсчёта: насыщенный на сенсоре помечен всегда; помеченный — насыщен или
            // обрезан.
            let raw_value = raw.samples[((y + VALID_AREA.top) * FRAME_WIDTH + x + VALID_AREA.left) as usize];
            let sensor_saturated = f32::from(raw_value) >= white;
            if sensor_saturated {
                assert!(probed.saturated_or_clipped, "насыщенный отсчёт без признака {at}");
                counts.sensor_saturated += 1;
            } else if clipped {
                counts.clipped_below_white += 1;
            }
            assert!(
                !probed.saturated_or_clipped || sensor_saturated || clipped,
                "признак без насыщения и обрезки {at}"
            );
            // Честный отсчёт: v / g возвращает линейное значение сенсора.
            if !probed.saturated_or_clipped {
                let cell = ((y & 1) * 2 + (x & 1)) as usize;
                let linear = (f32::from(raw_value) - black[cell]).max(0.0) / (white - black[cell]);
                let reconstructed = value / probed.sample_gain;
                let allowed = RECONSTRUCTION_RELATIVE_TOLERANCE * linear;
                assert!(
                    (reconstructed - linear).abs() <= allowed,
                    "v/g = {reconstructed}, linear = {linear} {at}"
                );
                counts.faithful += 1;
            }
        }
    }
    counts
}

/// Факты, которые получила стадия, — из тех же параметров, что у прохода уровней.
fn assert_facts_from_params(name: &str, facts: &PlaneMeaningFacts, params: &IspParams) {
    assert_eq!(facts.pattern(), params.pattern, "{name}");
    assert_eq!(facts.extent(), extent_of(VALID_AREA), "{name}");
    assert_eq!(facts.black_levels(), params.levels.black_pattern(), "{name}");
    assert_eq!(facts.white_level(), params.levels.white(), "{name}");
    assert_eq!(facts.white_balance(), &params.white_balance, "{name}");
    let expected_clip = match params.white_policy {
        WhitePolicy::SensorLevel => PlaneClipPolicy::UniformClip { level: 1.0 },
        WhitePolicy::PerPoint => PlaneClipPolicy::PerPointWhiteLevel,
    };
    assert_eq!(facts.clip_policy(), expected_clip, "{name}");
}

#[test]
fn front_pass_stage_gets_per_sample_gain_clip_and_saturation_equal_to_the_cpu_reference() {
    let Some(context) = gpu_context_or_skip() else { return };
    for pattern in PATTERNS {
        for (base_name, base) in [
            ("legacy", ToneBase::Legacy),
            ("agx", ToneBase::Agx(AgxSettings::default())),
        ] {
            let name = format!("{pattern:?} {base_name}");
            let (spec, params) = params_for(pattern, base);
            let raw = raw_for(&spec);
            let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
            let run = run_front_pass_probe(&context, &gpu_source.source(), &params);
            assert_facts_from_params(&name, &run.facts, &params);
            assert!(
                matches!(run.facts.lens_shading(), PlaneLensShading::CellCentre(map) if Arc::ptr_eq(map, match &params.lens_shading {
                    isp_model::lens_shading::LensShadingStep::Apply(applied) => applied,
                    isp_model::lens_shading::LensShadingStep::Skip(_) => panic!("в параметрах есть карта"),
                })),
                "{name}: передний проход отдаёт виньетирование по центру ячейки 2×2 той же картой"
            );
            let counts = assert_probe_matches_cpu(&name, &raw, &params, &run);
            assert!(
                counts.sensor_saturated > 0 && counts.faithful > 100,
                "{name}: {counts:?}"
            );
            if base_name == "legacy" {
                // У прежней основы g > 1 в углу карты: отсчёты обрезаны по 1,0, не будучи насыщенными на сенсоре.
                assert!(counts.clipped_below_white > 0, "{name}: {counts:?}");
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn v4_chain_hands_its_stage_the_same_meaning_as_the_front_pass() {
    let Some(context) = gpu_context_or_skip() else { return };
    for (pattern, base) in [
        (BayerPattern::BGGR, ToneBase::Legacy),
        (BayerPattern::GRBG, ToneBase::Agx(AgxSettings::default())),
    ] {
        let name = format!("V4 {pattern:?} {base:?}");
        let (spec, params) = params_for(pattern, base);
        let raw = raw_for(&spec);
        let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
        let run = run_v4_probe(&context, &gpu_source.source(), &params);
        assert_facts_from_params(&name, &run.facts, &params);
        let counts = assert_probe_matches_cpu(&name, &raw, &params, &run);
        assert!(
            counts.sensor_saturated > 0 && counts.faithful > 100,
            "{name}: {counts:?}"
        );
        // V4 работает по отсчёту (`PerSample`), передний проход — по центру ячейки 2×2 (`CellCentre`, бэклог 23);
        // у каждого своя плоскость бит-в-бит совпадает со своим CPU-эталоном и своим `PlaneMeaningFacts`.
        assert!(matches!(run.facts.lens_shading(), PlaneLensShading::PerSample(_)));
        let front = run_front_pass_probe(&context, &gpu_source.source(), &params);
        assert!(matches!(front.facts.lens_shading(), PlaneLensShading::CellCentre(_)));
        let front_counts = assert_probe_matches_cpu(&format!("front {name}"), &raw, &params, &front);
        assert!(front_counts.sensor_saturated > 0 && front_counts.faithful > 100);
    }
    assert_no_validation_errors(&context);
}

#[test]
fn a_writer_without_lens_shading_reports_not_applied_and_the_gain_is_the_balance_alone() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (spec, mapped) = params_for(BayerPattern::GBRG, ToneBase::Agx(AgxSettings::default()));
    let params = skipped(&mapped);
    let raw = raw_for(&spec);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    for (writer, run) in [
        (
            "передний проход",
            run_front_pass_probe(&context, &gpu_source.source(), &params),
        ),
        ("V4", run_v4_probe(&context, &gpu_source.source(), &params)),
    ] {
        assert_eq!(
            run.facts.lens_shading(),
            PlaneLensShading::NotApplied(LensShadingSkipReason::NotCalibrated),
            "{writer}"
        );
        let expected_plane = cpu_plane(&raw, VALID_AREA, &params);
        for (index, probed) in run.samples.iter().enumerate() {
            let (x, y) = (
                index as u32 % VALID_AREA.size.width,
                index as u32 / VALID_AREA.size.width,
            );
            let balance = params.white_balance.gain(params.pattern.channel_at(x, y));
            assert!(!probed.shading_applied, "{writer} ({x}, {y})");
            assert_eq!(probed.shading_gain, 1.0, "{writer} ({x}, {y})");
            assert_eq!(probed.sample_gain.to_bits(), balance.to_bits(), "{writer} ({x}, {y})");
            assert_eq!(
                probed.value.to_bits(),
                expected_plane[index].to_bits(),
                "{writer} ({x}, {y})"
            );
            // AgX без карты: белый точки — наименьшее усиление баланса.
            let lowest_balance = params
                .white_balance
                .as_array()
                .into_iter()
                .fold(f32::INFINITY, f32::min);
            assert_eq!(probed.clip_level, lowest_balance, "{writer} ({x}, {y})");
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn front_pass_with_an_empty_slot_or_a_read_only_stage_writes_the_reference_plane() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (spec, params) = params_for(BayerPattern::RGGB, ToneBase::Legacy);
    let raw = raw_for(&spec);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw10 { padding_bytes: 6 });
    let source = gpu_source.source();
    let expected = cpu_plane_cell_centre(&raw, VALID_AREA, &params);
    let extent = extent_of(VALID_AREA);
    let mut front =
        NormalizedPlaneFrontPass::new(&context, extent, &NormalizedPlaneFrontPassConfig::default()).unwrap();
    let mut probe = MeaningProbe::new(&context, extent);
    // Три кадра одним проходом: `record`, пустой слот, стадия «на месте», которая плоскость только читает.
    for case in ["record", "Empty", "probe"] {
        run_one_shot_blocking(&context, |command_buffer| {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            let input = front_input(&source, &params);
            let recorded = match case {
                "record" => front.record(command_buffer, 0, &input),
                "Empty" => front.record_with_mosaic_stage(command_buffer, 0, &input, MosaicStageSlot::Empty),
                _ => front.record_with_mosaic_stage(command_buffer, 0, &input, MosaicStageSlot::Stage(&mut probe)),
            };
            recorded
                .map(|_| ())
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: format!("{case}: {error}"),
                })?;
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        front.release_slot_after_fence(0).unwrap();
        probe.release_slot_after_fence(0).unwrap();
        let plane = read_plane(front.plane_for_next_pass().unwrap().buffer());
        let mismatched = plane
            .iter()
            .zip(&expected)
            .filter(|(gpu, cpu)| gpu.to_bits() != cpu.to_bits())
            .count();
        assert_eq!(mismatched, 0, "{case}: плоскость бит в бит как у эталона");
    }
    assert_no_validation_errors(&context);
}

#[test]
fn a_neighbour_stage_without_reserved_planes_is_refused_before_commands() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (spec, params) = params_for(BayerPattern::BGGR, ToneBase::Legacy);
    let raw = raw_for(&spec);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    let source = gpu_source.source();
    let extent = extent_of(VALID_AREA);
    let mut front =
        NormalizedPlaneFrontPass::new(&context, extent, &NormalizedPlaneFrontPassConfig::default()).unwrap();
    assert_eq!(
        NormalizedPlaneFrontPassConfig::default().neighbour_stage_planes,
        NeighbourStagePlanes::NotReserved,
        "по умолчанию запас не выделяется"
    );
    let mut stub = NeighbourReaderStub;
    // Пустой (null) командный буфер: отказ обязан случиться до первой команды, иначе запись в него упала бы.
    let outcome = front
        .record_with_mosaic_stage(
            ash::vk::CommandBuffer::null(),
            0,
            &front_input(&source, &params),
            MosaicStageSlot::Stage(&mut stub),
        )
        .map(|_| ());
    assert!(
        matches!(&outcome, Err(QualityError::InvalidInput { what }) if what.contains("Reserved")),
        "{outcome:?}"
    );
    assert!(matches!(
        front.plane_for_next_pass(),
        Err(QualityError::NormalizedPlaneNotWritten)
    ));
    assert_no_validation_errors(&context);
}

/// Бэклог 28: отказ `stage.check` происходит ДО записи буферов слота и привязки дескрипторов,
/// поэтому слот остаётся чистым и следующий кадр на том же слоте (без `release_slot_after_fence`)
/// проходит без ошибок и пишет эталонную плоскость.
#[test]
fn failing_stage_check_does_not_mutate_front_pass_slot() {
    struct RefusingStage;
    impl MosaicStage for RefusingStage {
        fn access(&self) -> isp_vulkan::quality::MosaicStageAccess {
            isp_vulkan::quality::MosaicStageAccess::InPlace
        }
        fn check(&self, _frame: &isp_vulkan::quality::MosaicStageFrame<'_>) -> Result<(), QualityError> {
            Err(QualityError::InvalidInput {
                what: "тестовый отказ check".to_owned(),
            })
        }
        fn record(
            &mut self,
            _command_buffer: ash::vk::CommandBuffer,
            _frame: &isp_vulkan::quality::MosaicStageFrame<'_>,
        ) -> Result<(), QualityError> {
            panic!("record не должен вызываться после отказа check");
        }
        fn release_slot_after_fence(&mut self, _frame_slot: usize) -> Result<(), QualityError> {
            Ok(())
        }
    }

    let Some(context) = gpu_context_or_skip() else { return };
    let (spec, params) = params_for(BayerPattern::RGGB, ToneBase::Legacy);
    let raw = raw_for(&spec);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw10 { padding_bytes: 6 });
    let source = gpu_source.source();
    let extent = extent_of(VALID_AREA);
    let mut front =
        NormalizedPlaneFrontPass::new(&context, extent, &NormalizedPlaneFrontPassConfig::default()).unwrap();
    let mut refusing = RefusingStage;
    let err = front.record_with_mosaic_stage(
        ash::vk::CommandBuffer::null(),
        0,
        &front_input(&source, &params),
        MosaicStageSlot::Stage(&mut refusing),
    );
    assert!(matches!(err, Err(QualityError::InvalidInput { .. })), "{err:?}");
    assert!(matches!(
        front.plane_for_next_pass(),
        Err(QualityError::NormalizedPlaneNotWritten)
    ));
    run_one_shot_blocking(&context, |command_buffer| {
        source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
        front
            .record(command_buffer, 0, &front_input(&source, &params))
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    front.release_slot_after_fence(0).unwrap();
    let got = read_plane(front.plane_for_next_pass().unwrap().buffer());
    let expected = cpu_plane_cell_centre(&raw, VALID_AREA, &params);
    assert_eq!(got.len(), expected.len());
    assert!(got.iter().zip(&expected).all(|(a, b)| a.to_bits() == b.to_bits()));
    assert_no_validation_errors(&context);
}
