//! Передний проход «разреза уровней» (`NormalizedPlaneFrontPass`) и видоискатель из его плоскости на GPU (RADV, полная
//! validation): кадр камеры → плоскость → видоискатель → картинка, в ОДНОМ командном буфере (как будет на стенде и в
//! продукте), против эталона `isp-model`; плоскость отдельно против плоскости CPU (чтобы провал указывал на проход).
//!
//! Плюс замер «плоскость против слитого прохода» на геометрии продукта (полезная область 4096×3072, настоящая
//! калибровка камеры «2», кадрирование в углу, где карта круче всего): это разница выборки виньетирования «по отсчёту»
//! против «по центру ячейки» (решение 174) — она должна быть малой, числа печатаются для отчёта.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod plane_support;
mod viewfinder_support;

use std::sync::Arc;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::{CorrectionStrength, LensShadingGainMap};
use isp_model::params::IspParams;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;
use isp_model::transfer::srgb_decode;
use isp_vulkan::quality::{
    NormalizedPlaneFrontInput, NormalizedPlaneFrontPass, NormalizedPlaneFrontPassConfig, QualityError, StreamGeneration,
};
use isp_vulkan::viewfinder::{
    IspStage, IspStageSet, OutputAllocation, ViewfinderFrame, ViewfinderGeometry, ViewfinderIsp, ViewfinderPlaneFrame,
    ViewfinderStorageFormat,
};
use lens_shading_support::{asymmetric_map, with_map};
use plane_support::{cpu_plane_cell_centre, plane_stages, read_plane, reference_from_plane_semantics};
use viewfinder_support::{
    ErrorAllowance, GpuSource, ONE_LSB, ParamsSpec, RawFrame, SourceLayout, ViewfinderRun, assert_no_validation_errors,
    gpu_context_or_skip, measure_parity_with_pixels, readback, reference_upright_encoded_in_valid_area, test_config,
};

/// Полезная область 64×48 со смещением (4, 2) в буфере 72×56.
const VALID_AREA: PixelRect = PixelRect {
    left: 4,
    top: 2,
    size: PixelSize::new(64, 48),
};
const CROP: PixelRect = PixelRect {
    left: 8,
    top: 4,
    size: PixelSize::new(52, 40),
};

fn valid_area_of(rect: PixelRect) -> ValidArea {
    ValidArea {
        left: rect.left,
        top: rect.top,
        width: rect.size.width,
        height: rect.size.height,
    }
}

fn extent_of(rect: PixelRect) -> ash::vk::Extent2D {
    plane_support::extent_of(rect)
}

/// Свет сцены малого кадра: градиент, шашечки, полоса выше белого после карты и пересвет сенсора в углу.
fn small_scene(x: u32, y: u32, channel: usize) -> f64 {
    let (local_x, local_y) = (x.wrapping_sub(VALID_AREA.left), y.wrapping_sub(VALID_AREA.top));
    if local_x >= 50 && local_y >= 38 {
        return 1.3;
    }
    if local_x >= 44 {
        return 0.65 + 0.3 * f64::from(local_y % 48) / 47.0 + 0.01 * channel as f64;
    }
    let checker = f64::from((x / 3 + y / 3) % 2);
    0.04 + 0.004 * f64::from(x) + 0.003 * f64::from(y) + 0.04 * checker + 0.02 * channel as f64
}

/// Буфер 72×56 целиком из сцены (вне полезной области — тоже сцена: проход обязан читать только область).
fn small_frame(spec: &ParamsSpec) -> RawFrame {
    RawFrame::from_linear(72, 56, spec.pattern, spec.levels(), small_scene)
}

/// Кадр камеры → передний проход → видоискатель из плоскости, одной отправкой; затем картинка и плоскость. Порядок
/// команд — как будет у стенда «цены разреза»: барьеры между проходами ставит передний проход (`record`).
fn front_then_viewfinder(
    context: &GpuContext,
    front: &mut NormalizedPlaneFrontPass,
    isp: &mut ViewfinderIsp,
    source: &MosaicSource,
    params: &IspParams,
    display: gpu_vulkan::swapchain::DisplayColorSpace,
    geometry: ViewfinderGeometry,
) -> (ViewfinderRun, Vec<f32>) {
    // Плоскость покрывает полезную область кадра видоискателя.
    let valid_area = valid_area_of(geometry.valid_area);
    run_one_shot_blocking(context, |command_buffer| {
        source.record_acquire_for(context, command_buffer, ConsumerStage::Compute);
        let plane = front
            .record(
                command_buffer,
                0,
                &NormalizedPlaneFrontInput {
                    source,
                    params,
                    valid_area,
                    stream: StreamGeneration(1),
                    sequence: 1,
                },
            )
            .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                what: format!("front: {error}"),
            })?;
        isp.record_from_plane(
            command_buffer,
            &ViewfinderPlaneFrame {
                plane,
                params,
                geometry,
                display_color_space: display,
                stages: plane_stages(),
                frame: BackdropFrameNumber(1),
                frame_slot: 0,
                reader: ConsumerStage::Fragment,
            },
        )
        .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
            what: format!("viewfinder: {error}"),
        })?;
        source.record_release_for(context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let run = readback(isp, 0);
    front.release_slot_after_fence(0).unwrap();
    let plane = read_plane(front.plane_for_next_pass().unwrap().buffer());
    (run, plane)
}

fn small_front_pass(context: &GpuContext) -> NormalizedPlaneFrontPass {
    NormalizedPlaneFrontPass::new(
        context,
        extent_of(VALID_AREA),
        &NormalizedPlaneFrontPassConfig::default(),
    )
    .unwrap()
}

#[test]
fn raw_frame_reaches_the_screen_through_front_pass_and_plane_viewfinder() {
    let Some(context) = gpu_context_or_skip() else { return };
    let cases = [
        (
            "legacy RAW10",
            ToneBase::Legacy,
            SourceLayout::Raw10 { padding_bytes: 6 },
        ),
        (
            "agx RAW10",
            ToneBase::Agx(AgxSettings::default()),
            SourceLayout::Raw10 { padding_bytes: 6 },
        ),
        ("agx RAW16", ToneBase::Agx(AgxSettings::default()), SourceLayout::Raw16),
    ];
    for (name, base, layout) in cases {
        let spec = ParamsSpec {
            tone_base: base,
            gamut: DisplayGamut::Srgb,
            ..ParamsSpec::default()
        };
        let params = with_map(&spec.build(), &asymmetric_map(22, 17));
        let raw = small_frame(&spec);
        let gpu_source = GpuSource::new(&context, &raw, layout);
        let source = gpu_source.source();
        let mut front = small_front_pass(&context);
        let mut isp = ViewfinderIsp::new(&context, &test_config(ViewfinderStorageFormat::HalfFloatOnly)).unwrap();
        let geometry = ViewfinderGeometry {
            valid_area: VALID_AREA,
            crop: CROP,
            sensor_orientation: SensorOrientation::Degrees90,
            allocation: OutputAllocation::Exact,
        };
        let (run, gpu_plane) = front_then_viewfinder(
            &context,
            &mut front,
            &mut isp,
            &source,
            &params,
            spec.display(),
            geometry,
        );
        // 1. Плоскость переднего прохода (2×2 ячейки, бэклог 23) — та же, что у CPU (`PerCellCentre`): бит в бит.
        let expected_plane = cpu_plane_cell_centre(&raw, VALID_AREA, &params);
        assert_eq!(gpu_plane.len(), expected_plane.len(), "{name}");
        let mismatched = gpu_plane
            .iter()
            .zip(&expected_plane)
            .filter(|(gpu, cpu)| gpu.to_bits() != cpu.to_bits())
            .count();
        assert_eq!(mismatched, 0, "{name}: отсчётов плоскости не бит в бит");
        // В сцене есть обрезанные светом отсчёты (у прежней основы — ровно 1, у AgX — свой белый точки выше 1).
        let clipped = expected_plane.iter().filter(|value| **value >= 1.0).count();
        assert!(clipped > 0, "{name}: в сцене нет обрезанных отсчётов");
        // 2. Картинка дошла до выхода и совпадает с эталоном (оба используют `PerCellCentre`, решение 174).
        let reference =
            reference_upright_encoded_in_valid_area(&raw, VALID_AREA, CROP, SensorOrientation::Degrees90, &params);
        assert_eq!((run.width, run.height), (reference.width, reference.height), "{name}");
        let parity = measure_parity_with_pixels(&run, reference.width, reference.height, &reference.pixels);
        eprintln!(
            "{name}: max |Δ| = {:.3e}, сверх шага хранения = {:.3e}",
            parity.max_abs, parity.math_excess
        );
        assert!(parity.nan_pixels.is_none(), "{name}: {parity:?}");
        let violations = parity.math_violations(name, ErrorAllowance::Standard);
        assert!(violations.is_empty(), "{name}: {violations:?}");
        // Картинка не пустая: не все пиксели одного цвета (тест ловит «ничего не записано»).
        let first = run.pixels[0];
        assert!(
            run.pixels.iter().any(|pixel| *pixel != first),
            "{name}: картинка однотонная"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn plane_is_absent_until_the_first_frame_and_wrong_input_is_refused_before_commands() {
    let Some(context) = gpu_context_or_skip() else { return };
    let spec = ParamsSpec::default();
    let params = spec.build();
    let raw = small_frame(&spec);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    let source = gpu_source.source();
    let mut front = small_front_pass(&context);
    assert!(
        matches!(
            front.plane_for_next_pass(),
            Err(QualityError::NormalizedPlaneNotWritten)
        ),
        "до первой записи плоскости нет"
    );
    // Полезная область другого размера и слот вне кольца — отказ до команд, плоскость по-прежнему «не записана».
    let wrong_area = ValidArea {
        width: VALID_AREA.size.width - 2,
        ..valid_area_of(VALID_AREA)
    };
    for (name, slot, valid_area) in [("область", 0, wrong_area), ("слот", 5, valid_area_of(VALID_AREA))] {
        let mut outcome = None;
        run_one_shot_blocking(&context, |command_buffer| {
            let input = NormalizedPlaneFrontInput {
                source: &source,
                params: &params,
                valid_area,
                stream: StreamGeneration(1),
                sequence: 1,
            };
            outcome = Some(front.record(command_buffer, slot, &input).map(|_| ()));
            Ok(())
        })
        .unwrap();
        assert!(
            matches!(outcome, Some(Err(QualityError::InvalidInput { .. }))),
            "{name}: {outcome:?}"
        );
        assert!(
            matches!(
                front.plane_for_next_pass(),
                Err(QualityError::NormalizedPlaneNotWritten)
            ),
            "{name}"
        );
    }
    // Слот без release после записи: другой кадр в тот же слот отвергается (набор дескрипторов слота занят до fence);
    // после release — записывается, и плоскость — уже от нового кадра.
    let other_spec = ParamsSpec {
        black: [60.0; 4],
        ..spec
    };
    let other_raw = RawFrame::from_linear(72, 56, spec.pattern, spec.levels(), |x, y, channel| {
        small_scene(x, y, channel) * 0.5
    });
    let other_source_owner = GpuSource::new(&context, &other_raw, SourceLayout::Raw16);
    let other_source = other_source_owner.source();
    let other_params = other_spec.build();
    let record_slot_zero = |front: &mut NormalizedPlaneFrontPass, source: &MosaicSource, params: &IspParams| {
        let mut outcome = None;
        run_one_shot_blocking(&context, |command_buffer| {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            let input = NormalizedPlaneFrontInput {
                source,
                params,
                valid_area: valid_area_of(VALID_AREA),
                stream: StreamGeneration(1),
                sequence: 1,
            };
            outcome = Some(front.record(command_buffer, 0, &input).map(|plane| plane.extent()));
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        outcome.expect("замыкание вызвано")
    };
    assert_eq!(
        record_slot_zero(&mut front, &source, &params).unwrap(),
        extent_of(VALID_AREA)
    );
    assert!(front.plane_for_next_pass().is_ok(), "после записи плоскость есть");
    assert_eq!(
        read_plane(front.plane_for_next_pass().unwrap().buffer()),
        cpu_plane_cell_centre(&raw, VALID_AREA, &params)
    );
    assert!(
        record_slot_zero(&mut front, &other_source, &other_params).is_err(),
        "набор слота занят до release_slot_after_fence"
    );
    front.release_slot_after_fence(0).unwrap();
    assert!(record_slot_zero(&mut front, &other_source, &other_params).is_ok());
    let other_plane = cpu_plane_cell_centre(&other_raw, VALID_AREA, &other_params);
    assert_eq!(
        read_plane(front.plane_for_next_pass().unwrap().buffer()),
        other_plane,
        "плоскость нового кадра"
    );
    assert_no_validation_errors(&context);
}

// ===== Плоскость против слитого прохода на геометрии продукта =====

/// Полезная область основного потока видоискателя (вся активная область сенсора камеры «2»).
const PRODUCT_AREA: PixelRect = PixelRect {
    left: 0,
    top: 0,
    size: PixelSize::new(4096, 3072),
};
/// Ступень fp16 в [0,5; 1): 2⁻¹¹.
const FP16_STEP_BELOW_ONE: f32 = 1.0 / 2048.0;
/// Кадрирование в левом верхнем углу: там карта настоящей калибровки круче всего.
const CORNER_CROP: PixelRect = PixelRect {
    left: 0,
    top: 0,
    size: PixelSize::new(512, 384),
};

/// Свет сцены продукта: средний серый с мелкой текстурой (меняется внутри ячейки 2×2), полоса светов, которые карта
/// угла выводит за белый, и пересвеченное пятно сенсора.
fn product_scene(x: u32, y: u32, channel: usize) -> f64 {
    if (100..160).contains(&x) && (100..140).contains(&y) {
        return 1.3;
    }
    if (200..260).contains(&x) && y < 384 {
        return 0.55 + 0.4 * f64::from(y % 384) / 383.0;
    }
    let texture = 0.03 * f64::from((x * 7 + y * 3) % 5) / 4.0;
    0.12 + texture + 0.02 * channel as f64 + 0.05 * f64::from(x % 512) / 511.0
}

/// Наибольшее отличие двух картинок одного размера: в кодах выхода (max |Δ|) и в линейном свете, относительно
/// (только каналы светлее 2 %: у тёмных относительная разница ничего не говорит).
fn encoded_difference<'a>(pairs: impl Iterator<Item = (&'a [f32], &'a [f32])>) -> (f32, f64) {
    let mut max_abs = 0.0_f32;
    let mut max_relative = 0.0_f64;
    for (left, right) in pairs {
        for channel in 0..3 {
            max_abs = max_abs.max((left[channel] - right[channel]).abs());
            let (left_linear, right_linear) = (
                f64::from(srgb_decode(left[channel])),
                f64::from(srgb_decode(right[channel])),
            );
            let brighter = left_linear.max(right_linear);
            if brighter > 0.02 {
                max_relative = max_relative.max((left_linear - right_linear).abs() / brighter);
            }
        }
    }
    (max_abs, max_relative)
}

/// Наибольшая относительная разница усиления виньетирования «по отсчёту» против «по центру ячейки» на кадрировании:
/// отношение отсчётов после стадии виньетирования (до баланса и обрезки) при двух выборках. Это и есть число
/// решения 174, без тона и без хранения.
fn shading_gain_difference(raw: &RawFrame, params: &IspParams) -> f64 {
    use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, apply_lens_shading_sampled};
    let normalized = isp_model::levels::normalize_levels(&raw.mosaic(CORNER_CROP).unwrap(), &params.levels);
    let place = CropInValidArea::at(CORNER_CROP.left, CORNER_CROP.top, PRODUCT_AREA.size).unwrap();
    let shade = |sampling| {
        apply_lens_shading_sampled(&normalized, &params.lens_shading, place, sampling)
            .unwrap()
            .0
    };
    let (per_sample, per_cell) = (
        shade(LensShadingSampling::PerSample),
        shade(LensShadingSampling::PerCellCentre),
    );
    per_sample
        .samples()
        .iter()
        .zip(per_cell.samples())
        .filter(|(sample, _)| **sample > 0.0)
        .map(|(sample, cell)| f64::from((sample - cell).abs() / sample.max(*cell)))
        .fold(0.0, f64::max)
}

#[test]
fn plane_differs_from_the_fused_pass_only_by_per_sample_shading_on_product_geometry() {
    let Some(context) = gpu_context_or_skip() else { return };
    let calibration = lens_shading_support::real_calibration_of_camera_2();
    let map = LensShadingGainMap::for_stream(
        &calibration,
        &camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(lens_shading_support::ACTIVE_ARRAY),
        PRODUCT_AREA.size,
        CorrectionStrength::FULL,
    )
    .expect("карта потока из настоящей калибровки");
    let map = Arc::new(map);
    let geometry = ViewfinderGeometry {
        valid_area: PRODUCT_AREA,
        crop: CORNER_CROP,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let base_spec = ParamsSpec::default();
    let raw = RawFrame::from_linear(4096, 3072, base_spec.pattern, base_spec.levels(), product_scene);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    let source = gpu_source.source();
    let config = test_config(ViewfinderStorageFormat::HalfFloatOnly);
    let fused_stages = IspStageSet::ALL.without(IspStage::AwbStatistics);
    for (name, base) in [
        ("legacy", ToneBase::Legacy),
        ("agx", ToneBase::Agx(AgxSettings::default())),
    ] {
        let spec = ParamsSpec {
            tone_base: base,
            ..base_spec
        };
        let params = with_map(&spec.build(), &map);
        // Слитый проход (продукт без статистики).
        let mut fused_isp = ViewfinderIsp::new(&context, &config).unwrap();
        run_one_shot_blocking(&context, |command_buffer| {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            fused_isp
                .record(
                    command_buffer,
                    &ViewfinderFrame {
                        source: &source,
                        params: &params,
                        geometry,
                        display_color_space: spec.display(),
                        stages: fused_stages,
                        frame: BackdropFrameNumber(1),
                        frame_slot: 0,
                        reader: ConsumerStage::Fragment,
                    },
                )
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: format!("fused: {error}"),
                })?;
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        let fused = readback(&mut fused_isp, 0);
        // Передний проход + видоискатель из плоскости.
        let mut front = NormalizedPlaneFrontPass::new(
            &context,
            extent_of(PRODUCT_AREA),
            &NormalizedPlaneFrontPassConfig::default(),
        )
        .unwrap();
        let mut plane_isp = ViewfinderIsp::new(&context, &config).unwrap();
        let (plane, _) = front_then_viewfinder(
            &context,
            &mut front,
            &mut plane_isp,
            &source,
            &params,
            spec.display(),
            geometry,
        );
        // Числа для отчёта — на эталонах CPU (без шага хранения fp16): GPU совпадает с каждым из них в допуске
        // `Standard` (`viewfinder_plane_source.rs`, `viewfinder_lens_shading.rs`), а разница fp16-картинок квантована
        // ступенью хранения (2⁻¹¹ у 1,0 ≈ 0,12 % линейного света — совпадение с числом решения 174 случайно).
        let cpu_plane_image =
            reference_from_plane_semantics(&raw, PRODUCT_AREA, CORNER_CROP, SensorOrientation::Degrees0, &params);
        let cpu_fused_image = reference_upright_encoded_in_valid_area(
            &raw,
            PRODUCT_AREA,
            CORNER_CROP,
            SensorOrientation::Degrees0,
            &params,
        );
        let (cpu_abs, cpu_relative) = encoded_difference(
            cpu_plane_image
                .pixels
                .iter()
                .zip(&cpu_fused_image.pixels)
                .map(|(left, right)| (left.as_slice(), right.as_slice())),
        );
        let gain_relative = shading_gain_difference(&raw, &params);
        let (gpu_abs, _) = encoded_difference(
            fused
                .pixels
                .iter()
                .zip(&plane.pixels)
                .map(|(left, right)| (left.as_slice(), right.as_slice())),
        );
        eprintln!(
            "{name}: угол 512×384 кадра 4096×3072, настоящая калибровка: усиление по отсчёту против центра ячейки — до \
             {:.4} %; эталоны CPU плоскость/слитый — max |Δ| кода {cpu_abs:.3e} ({:.3} LSB 10 бит), линейный свет до \
             {:.4} %; GPU fp16 — max |Δ| {gpu_abs:.3e} ({:.2} ступени fp16 у 1,0)",
            gain_relative * 100.0,
            cpu_abs / ONE_LSB,
            cpu_relative * 100.0,
            gpu_abs / FP16_STEP_BELOW_ONE,
        );
        // После перевода переднего прохода на 2×2 ячейки (`PerCellCentre`, бэклог 23) плоскость
        // и слитый видоискатель используют ОДНУ и ту же выборку карты виньетирования, поэтому
        // на GPU fp16 их картинка совпадает (разница < 1 ступени 10-битного экрана, на практике 0).
        assert!(
            cpu_abs < ONE_LSB && gpu_abs < ONE_LSB,
            "{name}: {cpu_abs:.3e} / {gpu_abs:.3e}"
        );
        assert!(gain_relative < 0.002, "{name}: усиление {:.4} %", gain_relative * 100.0);
    }
    assert_no_validation_errors(&context);
}
