//! Видоискатель из нормированной плоскости мозаики (план `denoise`, сессия 05, шаг 0) на GPU (RADV, полная validation)
//! против эталона `isp-model` той же семантики: уровни, виньетирование и белый точки ПО ОТСЧЁТУ, баланс с обрезкой,
//! затем демозаик Preview 2×2 и хвост цвета с белым точки тона в ЦЕНТРЕ ячейки (`plane_support`).
//!
//! # Допуск
//! [`ErrorAllowance::Standard`] (ошибка математики сверх шага хранения ≤ 1e-5) и ни одного не-числа. Это тот же допуск,
//! что у слитого прохода на тех же основах с картой виньетирования (`viewfinder_lens_shading.rs`,
//! `viewfinder_agx_parity.rs`): источник-плоскость не добавляет вычислений — он только читает четыре готовых отсчёта
//! вместо уровней, виньетирования и баланса; демозаик и хвост цвета — те же строки шейдера.
//!
//! # Чем доказано, что тест что-то проверяет
//! * Полезная область лежит со смещением внутри буфера, кадрирование — со смещением внутри неё, поворот — все четыре:
//!   неверная адресация плоскости (строка, начало области) ломает паритет.
//! * Карта крутая и несимметричная, в сцене пересветы сенсора и отсчёты, которые карта и баланс выводят за белый:
//!   обрезка по белому отсчёта и белый ячейки для тона различимы; контроль — тот же кадр против эталона слитого прохода
//!   (виньетирование по центру ячейки) расходится заметно сильнее допуска.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod plane_support;
mod viewfinder_support;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::storage_image::StorageImageFormat;
use isp_model::cfa::BayerPattern;
use isp_model::params::IspParams;
use isp_model::tone::aces::AcesSettings;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;
use isp_model::tone::filmic::FilmicSettings;
use isp_vulkan::normalized_plane::{NormalizedMosaicPlane, NormalizedPlaneError};
use isp_vulkan::viewfinder::{
    AwbReduction, AwbReductionPolicy, IspStage, OutputAllocation, VariantPrewarm, ViewfinderError, ViewfinderGeometry,
    ViewfinderIsp, ViewfinderIspConfig, ViewfinderStorageFormat,
};
use lens_shading_support::{asymmetric_map, with_map};
use plane_support::{
    PlaneRequest, cpu_plane, extent_of, plane_stages, reference_from_plane_semantics, run_plane_frame,
    try_record_plane, upload_plane,
};
use viewfinder_support::{
    ErrorAllowance, GpuSource, ParamsSpec, RawFrame, RunRequest, SourceLayout, UprightPixels,
    assert_no_validation_errors, gpu_context_or_skip, measure_parity_with_pixels, readback, record_and_submit,
    reference_upright_encoded_in_valid_area, test_config,
};

/// Полезная область 64×48 со смещением (4, 2) в буфере 72×56 (за её краем — белый 1023).
const VALID_AREA: PixelRect = PixelRect {
    left: 4,
    top: 2,
    size: PixelSize::new(64, 48),
};
const BUFFER_WIDTH: u32 = 72;
const BUFFER_HEIGHT: u32 = 56;
/// Кадрирование со смещением (6, 4) внутри полезной области.
const CROP: PixelRect = PixelRect {
    left: 10,
    top: 6,
    size: PixelSize::new(48, 36),
};

const ALL_PATTERNS: [BayerPattern; 4] = [
    BayerPattern::RGGB,
    BayerPattern::BGGR,
    BayerPattern::GRBG,
    BayerPattern::GBRG,
];
const ALL_ORIENTATIONS: [SensorOrientation; 4] = [
    SensorOrientation::Degrees0,
    SensorOrientation::Degrees90,
    SensorOrientation::Degrees180,
    SensorOrientation::Degrees270,
];

/// Четыре модели основы тона с умолчаниями.
fn every_base() -> [(&'static str, ToneBase); 4] {
    [
        ("legacy", ToneBase::Legacy),
        ("agx", ToneBase::Agx(AgxSettings::default())),
        ("aces", ToneBase::Aces(AcesSettings::default())),
        ("filmic", ToneBase::Filmic(FilmicSettings::default())),
    ]
}

/// Свет сцены в пикселе полезной области: градиент с шашечками, правая полоса — 0,6…0,95 (карта ≤ 2,35 и баланс
/// выводят её за белый, но сенсор не насыщен), нижний правый угол — пересвет сенсора (свет 1,3 → код 1023).
fn scene_light(x: u32, y: u32, channel: usize) -> f64 {
    let (width, height) = (VALID_AREA.size.width, VALID_AREA.size.height);
    if x >= width - 12 && y >= height - 10 {
        return 1.3;
    }
    if x >= width - 20 {
        return 0.6 + 0.35 * f64::from(y) / f64::from(height - 1) + 0.01 * channel as f64;
    }
    let gradient = 0.5 * f64::from(x) / f64::from(width - 1) + 0.5 * f64::from(y) / f64::from(height - 1);
    let checker = f64::from((x / 3 + y / 3) % 2);
    0.03 + 0.25 * gradient + 0.04 * checker + 0.02 * channel as f64
}

/// Буфер кадра больше полезной области; за её краем — белый (неверная адресация видна сразу).
fn padded_frame(spec: &ParamsSpec) -> RawFrame {
    let inner = RawFrame::from_linear(
        VALID_AREA.size.width,
        VALID_AREA.size.height,
        spec.pattern,
        spec.levels(),
        scene_light,
    );
    RawFrame::from_fn(BUFFER_WIDTH, BUFFER_HEIGHT, spec.pattern, |x, y, _| {
        let inside_x = (VALID_AREA.left..VALID_AREA.left + VALID_AREA.size.width).contains(&x);
        let inside_y = (VALID_AREA.top..VALID_AREA.top + VALID_AREA.size.height).contains(&y);
        if inside_x && inside_y {
            inner.samples[((y - VALID_AREA.top) * VALID_AREA.size.width + (x - VALID_AREA.left)) as usize]
        } else {
            1023
        }
    })
}

fn geometry(orientation: SensorOrientation) -> ViewfinderGeometry {
    ViewfinderGeometry {
        valid_area: VALID_AREA,
        crop: CROP,
        sensor_orientation: orientation,
        allocation: OutputAllocation::Exact,
    }
}

fn spec_for(pattern: BayerPattern, base: ToneBase) -> ParamsSpec {
    ParamsSpec {
        pattern,
        tone_base: base,
        ..ParamsSpec::default()
    }
}

/// Параметры с крутой несимметричной картой 22×17 (границы клеток проходят и внутри ячеек 2×2).
fn params_with_map(spec: &ParamsSpec) -> IspParams {
    with_map(&spec.build(), &asymmetric_map(22, 17))
}

/// Конфиг ISP: формат выхода и способ сведения AWB (у плоскости статистики нет, но вариант SPIR-V свой).
fn config(format: ViewfinderStorageFormat, reduction: AwbReductionPolicy) -> ViewfinderIspConfig {
    ViewfinderIspConfig {
        awb_reduction: reduction,
        ..test_config(format)
    }
}

/// Прогон кадра плоскости в новом ISP с этим конфигом.
fn run_plane(
    context: &GpuContext,
    config: &ViewfinderIspConfig,
    plane: &DeviceBuffer,
    params: &IspParams,
    spec: &ParamsSpec,
    orientation: SensorOrientation,
) -> (viewfinder_support::ViewfinderRun, AwbReduction) {
    let mut isp = ViewfinderIsp::new(context, config).unwrap();
    let request = PlaneRequest {
        plane: NormalizedMosaicPlane::new(plane, extent_of(VALID_AREA)),
        params,
        geometry: geometry(orientation),
        display: spec.display(),
        stages: plane_stages(),
    };
    (run_plane_frame(context, &mut isp, &request, 0), isp.awb_reduction())
}

/// Мера паритета против эталона: допуск `Standard`, без не-чисел.
fn assert_standard_parity(name: &str, run: &viewfinder_support::ViewfinderRun, reference: &UprightPixels) {
    let parity = measure_parity_with_pixels(run, reference.width, reference.height, &reference.pixels);
    eprintln!(
        "{name}: max |Δ| = {:.3e}, сверх шага хранения = {:.3e}, доля > 1 LSB = {:.4}",
        parity.max_abs, parity.math_excess, parity.over_one_lsb
    );
    assert!(parity.nan_pixels.is_none(), "{name}: не-число: {parity:?}");
    let violations = parity.math_violations(name, ErrorAllowance::Standard);
    assert!(violations.is_empty(), "{name}: {violations:?}");
}

#[test]
fn plane_source_matches_plane_semantics_reference_for_every_tone_base_and_cfa_layout() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Каждой раскладке — свой поворот; формат и способ сведения меняются по основам: все четыре новых варианта
    // SPIR-V (2 формата × 2 сведения) создаются хотя бы раз.
    let variants = [
        (
            ViewfinderStorageFormat::HalfFloatOnly,
            AwbReductionPolicy::SharedMemoryOnly,
        ),
        (
            ViewfinderStorageFormat::PreferTenBitUnorm,
            AwbReductionPolicy::SharedMemoryOnly,
        ),
        (
            ViewfinderStorageFormat::HalfFloatOnly,
            AwbReductionPolicy::SubgroupWhenSupported,
        ),
        (
            ViewfinderStorageFormat::PreferTenBitUnorm,
            AwbReductionPolicy::SubgroupWhenSupported,
        ),
    ];
    for ((base_name, base), (format, reduction)) in every_base().into_iter().zip(variants) {
        let config = config(format, reduction);
        for (pattern, orientation) in ALL_PATTERNS.into_iter().zip(ALL_ORIENTATIONS) {
            let spec = spec_for(pattern, base);
            let params = params_with_map(&spec);
            let raw = padded_frame(&spec);
            let plane = upload_plane(&context, &cpu_plane(&raw, VALID_AREA, &params));
            let (run, resolved_reduction) = run_plane(&context, &config, &plane, &params, &spec, orientation);
            let name = format!("{base_name} {pattern:?} {orientation:?} {format:?} {reduction:?}");
            // Вариант действительно тот, что задуман (RADV умеет и 10-битный storage, и арифметику subgroup): иначе
            // половина новых SPIR-V молча не создавалась бы.
            let expected_format = match format {
                ViewfinderStorageFormat::HalfFloatOnly => StorageImageFormat::Rgba16Float,
                ViewfinderStorageFormat::PreferTenBitUnorm => StorageImageFormat::A2B10G10R10Unorm,
            };
            assert_eq!(run.format, expected_format, "{name}");
            let expected_reduction = match reduction {
                AwbReductionPolicy::SharedMemoryOnly => AwbReduction::SharedMemoryWindow,
                AwbReductionPolicy::SubgroupWhenSupported => AwbReduction::SubgroupSingleTile,
            };
            assert_eq!(resolved_reduction, expected_reduction, "{name}");
            let reference = reference_from_plane_semantics(&raw, VALID_AREA, CROP, orientation, &params);
            assert_standard_parity(&name, &run, &reference);
            assert_eq!(run.report.awb_statistics, None, "{name}: у плоскости статистики нет");
            // Контроль различимости: эталон слитого прохода (виньетирование и белый по центру ячейки) на этой карте
            // заметно другой — значит, сверка выше действительно видит семантику «по отсчёту».
            let fused = reference_upright_encoded_in_valid_area(&raw, VALID_AREA, CROP, orientation, &params);
            let control = measure_parity_with_pixels(&run, fused.width, fused.height, &fused.pixels);
            assert!(
                control.math_excess > 1.0e-4,
                "{name}: плоскость неотличима от слитого прохода: {control:?}"
            );
        }
    }
    assert_no_validation_errors(&context);
}

/// Кадр плоскости 64×48 для тестов отказов (легаси, BGGR).
fn refusal_setup(context: &GpuContext) -> (ParamsSpec, IspParams, DeviceBuffer) {
    let spec = ParamsSpec::default();
    let params = params_with_map(&spec);
    let raw = padded_frame(&spec);
    let plane = upload_plane(context, &cpu_plane(&raw, VALID_AREA, &params));
    (spec, params, plane)
}

/// Ничего не создано и не записано: ни пайплайна, ни картинки.
fn assert_isp_untouched(isp: &ViewfinderIsp, name: &str) {
    let stats = isp.variant_stats();
    assert_eq!(
        stats.created_in_frame, 0,
        "{name}: пайплайн не компилируется для отвергнутого кадра"
    );
    assert_eq!(isp.cached_pipeline_variants(), 0, "{name}");
    assert!(
        isp.image().is_none(),
        "{name}: картинка не выделяется для отвергнутого кадра"
    );
}

#[test]
fn awb_statistics_and_writer_stages_are_refused_before_any_pipeline_or_image() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (spec, params, plane) = refusal_setup(&context);
    let mut isp = ViewfinderIsp::new(&context, &test_config(ViewfinderStorageFormat::HalfFloatOnly)).unwrap();
    let request = |stages| PlaneRequest {
        plane: NormalizedMosaicPlane::new(&plane, extent_of(VALID_AREA)),
        params: &params,
        geometry: geometry(SensorOrientation::Degrees0),
        display: spec.display(),
        stages,
    };
    // Продуктовый набор стадий со статистикой — отдельный отказ.
    let outcome = try_record_plane(
        &context,
        &mut isp,
        &request(isp_vulkan::viewfinder::IspStageSet::ALL),
        0,
    );
    assert_eq!(outcome, Err(ViewfinderError::AwbStatisticsNeedCameraSource));
    assert_isp_untouched(&isp, "статистика");
    // Выключенная стадия писателя плоскости — отказ с именем стадии.
    let without_balance = plane_stages().without(IspStage::WhiteBalance);
    let outcome = try_record_plane(&context, &mut isp, &request(without_balance), 0);
    assert_eq!(
        outcome,
        Err(ViewfinderError::StageAppliedByPlaneWriter {
            stage: IspStage::WhiteBalance
        })
    );
    assert_isp_untouched(&isp, "баланс");
    // Тот же ISP после отказов записывает правильный кадр.
    let run = run_plane_frame(&context, &mut isp, &request(plane_stages()), 0);
    assert_eq!((run.width, run.height), (CROP.size.width / 2, CROP.size.height / 2));
    assert_no_validation_errors(&context);
}

#[test]
fn wrong_plane_layout_or_extent_is_refused_with_its_own_error_before_recording() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (spec, params, plane) = refusal_setup(&context);
    let valid_extent = extent_of(VALID_AREA);
    // Буфер на два отсчёта длиннее плоскости.
    let longer = DeviceBuffer::new(&context, NormalizedMosaicPlane::bytes_for(valid_extent) + 8).unwrap();
    // Плоскость на две строки ниже полезной области (байты ровно под её собственный размер).
    let shorter_extent = ash::vk::Extent2D {
        width: valid_extent.width,
        height: valid_extent.height - 2,
    };
    let shorter = DeviceBuffer::new(&context, NormalizedMosaicPlane::bytes_for(shorter_extent)).unwrap();
    // Нечётный размер плоскости.
    let odd_extent = ash::vk::Extent2D {
        width: valid_extent.width - 1,
        height: valid_extent.height,
    };
    let odd = DeviceBuffer::new(&context, NormalizedMosaicPlane::bytes_for(odd_extent)).unwrap();
    let cases: [(&str, NormalizedMosaicPlane<'_>, ViewfinderError); 3] = [
        (
            "буфер длиннее",
            NormalizedMosaicPlane::new(&longer, valid_extent),
            ViewfinderError::NormalizedPlane(NormalizedPlaneError::SizeMismatch {
                width: 64,
                height: 48,
                expected_bytes: 64 * 48 * 4,
                actual_bytes: 64 * 48 * 4 + 8,
            }),
        ),
        (
            "не та полезная область",
            NormalizedMosaicPlane::new(&shorter, shorter_extent),
            ViewfinderError::NormalizedPlane(NormalizedPlaneError::ExtentMismatch {
                plane: shorter_extent,
                valid_area: valid_extent,
            }),
        ),
        (
            "нечётный размер",
            NormalizedMosaicPlane::new(&odd, odd_extent),
            ViewfinderError::NormalizedPlane(NormalizedPlaneError::NotCellAligned { width: 63, height: 48 }),
        ),
    ];
    let mut isp = ViewfinderIsp::new(&context, &test_config(ViewfinderStorageFormat::HalfFloatOnly)).unwrap();
    for (name, wrong_plane, expected) in cases {
        let request = PlaneRequest {
            plane: wrong_plane,
            params: &params,
            geometry: geometry(SensorOrientation::Degrees0),
            display: spec.display(),
            stages: plane_stages(),
        };
        assert_eq!(
            try_record_plane(&context, &mut isp, &request, 0),
            Err(expected),
            "{name}"
        );
        assert_isp_untouched(&isp, name);
    }
    // Правильная плоскость на том же ISP проходит.
    let request = PlaneRequest {
        plane: NormalizedMosaicPlane::new(&plane, valid_extent),
        params: &params,
        geometry: geometry(SensorOrientation::Degrees0),
        display: spec.display(),
        stages: plane_stages(),
    };
    assert_eq!(try_record_plane(&context, &mut isp, &request, 0), Ok(()));
    assert_no_validation_errors(&context);
}

#[test]
fn first_plane_frame_prewarms_its_family_and_switching_tone_base_creates_no_pipeline() {
    let Some(context) = gpu_context_or_skip() else { return };
    let config = ViewfinderIspConfig {
        variant_prewarm: VariantPrewarm::OnRenderThread,
        ..test_config(ViewfinderStorageFormat::HalfFloatOnly)
    };
    let mut isp = ViewfinderIsp::new(&context, &config).unwrap();
    // Сначала кадр камеры СО статистикой: ISP «знает», что статистика в работе. Семейство плоскости всё равно не
    // должно заготавливать варианты плоскости со статистикой (их нельзя записать).
    let legacy_spec = ParamsSpec::default();
    let legacy_params = params_with_map(&legacy_spec);
    let raw = padded_frame(&legacy_spec);
    let camera_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    let source = camera_source.source();
    let camera_request = RunRequest {
        raw: &raw,
        layout: SourceLayout::Raw16,
        params: &legacy_params,
        geometry: geometry(SensorOrientation::Degrees0),
        display: legacy_spec.display(),
        stages: isp_vulkan::viewfinder::IspStageSet::ALL,
    };
    record_and_submit(&context, &mut isp, &camera_request, &source, 0, BackdropFrameNumber(1));
    readback(&mut isp, 0);
    let after_camera = isp.variant_stats();
    assert_eq!(after_camera.created_in_frame, 1);

    // Первый кадр плоскости: один вариант в кадре + три другие основы заготовкой (без статистики).
    let mut slot = 1;
    let mut stats_before = after_camera;
    for (index, (name, base)) in every_base().into_iter().enumerate() {
        let spec = spec_for(legacy_spec.pattern, base);
        let params = params_with_map(&spec);
        let plane = upload_plane(&context, &cpu_plane(&raw, VALID_AREA, &params));
        let request = PlaneRequest {
            plane: NormalizedMosaicPlane::new(&plane, extent_of(VALID_AREA)),
            params: &params,
            geometry: geometry(SensorOrientation::Degrees0),
            display: spec.display(),
            stages: plane_stages(),
        };
        let run = run_plane_frame(&context, &mut isp, &request, slot);
        slot = 1 - slot;
        let stats = isp.variant_stats();
        if index == 0 {
            assert_eq!(
                stats.created_in_frame,
                stats_before.created_in_frame + 1,
                "{name}: первый ключ плоскости"
            );
            assert_eq!(
                stats.created_by_prewarm,
                stats_before.created_by_prewarm + 3,
                "{name}: семейство плоскости — три другие основы, без вариантов со статистикой"
            );
        } else {
            assert_eq!(
                stats.created_in_frame, stats_before.created_in_frame,
                "{name}: смена основы без компиляции"
            );
            assert_eq!(stats.created_by_prewarm, stats_before.created_by_prewarm, "{name}");
        }
        stats_before = stats;
        // Заготовленный вариант — правильный: кадр этой основы совпадает с эталоном ЭТОЙ основы.
        let reference = reference_from_plane_semantics(&raw, VALID_AREA, CROP, SensorOrientation::Degrees0, &params);
        assert_standard_parity(&format!("заготовка {name}"), &run, &reference);
    }
    assert_no_validation_errors(&context);
}
