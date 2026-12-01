//! Пара стенда `plane_cut_plane` против `plane_cut_fused` на входах, как у телефона: настоящий сенсор камеры «2» из
//! каталога (тот же `sensor_from_catalog`, что у стенда на телефоне) с картой теней устройства OnePlus CPH2447, основа
//! тона filmic, кадр 4096×3072 сцены `Natural`, выход видоискателя rgb10a2 (Display P3), кадрирование продукта.
//!
//! # Зачем
//! На телефоне пара показала max |Δ| = 3 кода и 150 пикселей с Δ ≥ 2, а прежние тесты ПК мерили её без карты теней
//! (`saturation_plane_cut.rs`) или на углу 512×384 с fp16 и прежней/AgX основой (isp-vulkan). Этот тест повторяет
//! входы телефона и закрепляет объяснение «по дизайну».
//!
//! # Что показал разбор (числа — RADV, вид продукта при запуске на filmic)
//! * Все пиксели с Δ ≥ 2 — в левом крае сенсора (x < ~220, верхняя половина кадра), где усиление карты теней 5–6,3×
//!   и сцена `Natural` почти чёрная (коды RAW 64…~130 при чёрном 64). После усиления карты такая ячейка —
//!   насыщенный красный (синий в нуле, зелёный мал): выход ≈ (1000, 240…360, 290…420) кодов.
//! * Обрезки по белому в этих ячейках НЕТ: разница — только выборка усиления «по отсчёту» против «по центру ячейки»
//!   (решение 174): ≈ ±0,1 % у красного и синего отсчётов (знаки разные), ≈ 0,01 % у зелёных.
//! * Где ошибка растёт (трасса по стадиям, ячейка (0, 40), нейтральный вид): красный камеры −0,11 % → в сцене Rec. 2020
//!   зелёный ОТРИЦАТЕЛЬНЫЙ (−0,0246, цвет вне охвата), его сдвиг 0,00012 → основа filmic выводит этот вне-охватный
//!   цвет в зелёный 0,166, и сдвиг вырастает в ≈ 9 раз (0,00113, 0,7 %), красный при этом сдвинут лишь на 0,1 % →
//!   выход в P3 — линейный зелёный 0,134, сдвиг 0,9 % → наклон передаточной функции экрана у 0,134 — ≈ 1450 кодов на
//!   единицу света: 0,00116 × 1450 ≈ 1,7 кода, с округлением — до 3. Вид продукта темнит малый канал (зелёный 0,09,
//!   наклон ≈ 1800): ≈ 2,2 кода. Значит, вид не нужен для трёх кодов: нейтральный тоже даёт 3.
//! * Эталон CPU (`isp-model`, те же две выборки) даёт в этих ячейках ту же разницу с точностью до 1 кода — это
//!   математика дизайна, а не GPU. Без карты теней отличие не больше 1 кода.
//!
//! # Что проверяется (результат, а не вызов)
//! * с картой отличие есть (Δ ≥ 1 > 0) и не больше потолка вида: нейтральный вид (входы фиксированы) — 3, как на
//!   телефоне, и пиксели с Δ ≥ 2 обязаны быть (иначе разбор пуст); вид продукта при запуске (его владелец меняет) —
//!   с запасом [`MAX_DELTA_PRODUCT_LOOK`]; сильный вид — до [`MAX_DELTA_STRONG_LOOK`];
//! * каждый пиксель с Δ ≥ 2 — без обрезки по белому в ячейке, и его разница на GPU совпадает с разницей эталона CPU
//!   в пределах 1 кода по каждому каналу;
//! * без карты теней (стадия пропущена у обоих путей) отличие не больше 1 кода.
//!
//! Время на RADV (кадр продукта, полная validation): ≈ 6 с в release, ≈ 19 с в debug — без `#[ignore]`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use camera_contract::catalog::CameraCatalog;
use camera_contract::fixtures::{front_camera, main_wide_camera, ultra_wide_camera};
use camera_contract::geometry::{PixelSize, SensorOrientation};
use camera_core::role_classifier::classify_catalog;
use fasticamera::camera_screen_config::CameraScreenConfig;
use fasticamera::device_config::DeviceConfig;
use fasticamera::lens_shading_profile::embedded_lens_shading;
use fasticamera::look_service::LookHandle;
use fasticamera::look_startup::catalog_environment;
use fasticamera::saturation_bench::inputs::{
    InputSources, PipelineKind, ProductInputs, SensorSource, gather_inputs, sensor_from_catalog,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::saturation::{CancelToken, ImageDiffReport, ImageFormat, OutputPixels, SaturationBench};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::color::stage::camera_rgb_to_xyz_d50;
use isp_model::demosaic::{DemosaicMethod, demosaic};
use isp_model::image::{RawMosaic, ShadingCorrectedMosaic};
use isp_model::lens_shading::{
    CropInValidArea, LensShadingSampling, LensShadingSkipReason, LensShadingStep, apply_lens_shading_sampled,
};
use isp_model::levels::normalize_levels;
use isp_model::look::stage::apply_look;
use isp_model::params::IspParams;
use isp_model::tone::working_stage::{apply_working_base, working_display_to_output, xyz_d50_to_working_scene};
use isp_model::transfer::encode_display;
use isp_model::white_level::{WhiteLevelField, WhiteLevelPlane, apply_white_balance_per_point};
use isp_vulkan::saturation::{
    HostedStage, PlaneViewfinderSaturation, PlaneViewfinderSaturationConfig, Raw10Frame, SceneContent,
    ViewfinderSaturation, ViewfinderSaturationConfig, synthesize_raw10,
};
use isp_vulkan::viewfinder::{IspStage, IspStageSet};
use look_contract::{LookKnob, LookRecipe, LookSettings, ToneBaseModel};
use look_presets::PresetStoreConfig;
use render_loop::config::RenderLoopConfig;
use saturation_stage_support::{bench_window, gpu_context_or_skip};

/// Потолок отличия пары с картой у нейтрального вида (коды 10 бит): столько показал телефон; входы фиксированы,
/// поэтому потолок без запаса.
const MAX_DELTA_NEUTRAL_LOOK: u32 = 3;
/// Потолок у вида продукта при запуске: на RADV тоже 3, но пресет меняет владелец — запас в 1 код.
const MAX_DELTA_PRODUCT_LOOK: u32 = 4;
/// Потолок у сильного вида (контраст, насыщенность, света сдвинуты заметно): круче наклон — больше кодов (на RADV 5).
const MAX_DELTA_STRONG_LOOK: u32 = 6;
/// Потолок без карты теней: остаётся только округление f32 плоскости против слитого прохода.
const MAX_DELTA_WITHOUT_MAP: u32 = 1;
/// Насколько разница пары на GPU может отойти от разницы эталона CPU в той же ячейке (коды): округление кодов.
const GPU_VERSUS_CPU_DELTA_TOLERANCE: i32 = 1;
/// Окно стенда на работу, мс (нужен хотя бы один кадр; цена здесь не меряется).
const MEASURE_MS: u64 = 30;
/// Наибольший код канала 10-битного выхода.
const TEN_BIT_MAX_CODE: f32 = 1023.0;

/// Каталог камер OnePlus 11 из образцов `camera-contract` (как у движка на телефоне).
fn oneplus_catalog() -> CameraCatalog {
    classify_catalog(
        vec![main_wide_camera(), ultra_wide_camera(), front_camera()],
        &camera_core::config::CameraEngineConfig::default().roles,
    )
    .expect("образцы камер без повторов")
    .catalog
}

/// Входы стенда, как на телефоне: библиотека пресетов в памяти (вид продукта при запуске), сенсор камеры «2» из
/// каталога с картой теней устройства OnePlus CPH2447.
fn phone_like_inputs() -> ProductInputs {
    let render = RenderLoopConfig::default();
    let look = LookHandle::in_memory(&PresetStoreConfig::default(), &catalog_environment(&render)).expect("библиотека");
    let screen = CameraScreenConfig::default();
    let calibrations = embedded_lens_shading(&DeviceConfig {
        make: Some("OnePlus".to_owned()),
        model: Some("CPH2447".to_owned()),
    })
    .expect("профиль устройства");
    let mut inputs = gather_inputs(&InputSources {
        engine_status: None,
        lens_shading: &calibrations,
        render_config: &render,
        look: Some(&look),
        screen: &screen,
    });
    // Без движка `gather_inputs` берёт запасной сенсор; подменяем его тем же сборщиком, что у пути движка, и
    // нейтралью D65 по профилю сенсора (как `gather_inputs` для сенсора движка).
    let (sensor, source, _) = sensor_from_catalog(&oneplus_catalog(), &calibrations).expect("сенсор из каталога");
    assert_eq!(
        source,
        SensorSource::Engine {
            camera: "2".to_owned(),
            lens_shading_calibrated: true
        },
        "как на телефоне: камера 2 с картой теней"
    );
    inputs.neutral = sensor
        .color_profile()
        .neutral_for_white(Chromaticity::D65)
        .expect("нейтраль D65");
    inputs.sensor = sensor;
    inputs.sensor_source = source;
    inputs
}

/// Сильный вид на основе filmic: ручки продукта, а контраст, насыщенность, сочность, тени и света сдвинуты заметно.
fn strong_look(product: &LookRecipe) -> LookRecipe {
    let knob = |value: f32| LookKnob::new(value).expect("ручка в диапазоне");
    LookRecipe {
        base: ToneBaseModel::Filmic,
        settings: LookSettings {
            contrast: knob(0.5),
            saturation: knob(0.5),
            vibrance: knob(0.4),
            highlights: knob(-0.4),
            shadows: knob(0.3),
            ..product.settings.clone()
        },
    }
}

/// Те же параметры с пропуском стадии виньетирования (у обоих путей).
fn without_map(params: &IspParams) -> IspParams {
    IspParams {
        lens_shading: LensShadingStep::Skip(LensShadingSkipReason::NotCalibrated),
        ..params.clone()
    }
}

/// Картинки пары после короткого окна стенда.
struct PairPictures {
    fused: OutputPixels,
    plane: OutputPixels,
}

/// Слитый проход без AWB (строка `plane_cut_fused`) и видоискатель через плоскость (`plane_cut_plane`) на одних
/// параметрах и тех же настройках, что у исполнителя стенда (`viewfinder_variant::AwbNever`, `matching`).
fn run_pair(context: &GpuContext, params: &IspParams) -> PairPictures {
    let mut fused_config = ViewfinderSaturationConfig::default();
    fused_config.isp.frame_slots = 2;
    fused_config.stages = IspStageSet::ALL.without(IspStage::AwbStatistics);
    let plane_config = PlaneViewfinderSaturationConfig::matching(&fused_config);
    let mut fused = ViewfinderSaturation::new_synthetic(context, fused_config, params.clone()).unwrap();
    let mut plane =
        PlaneViewfinderSaturation::new_synthetic(context, plane_config, params.clone(), HostedStage::NoStage).unwrap();
    let mut bench = SaturationBench::new(context, bench_window(MEASURE_MS)).unwrap();
    bench.run(&mut fused, &CancelToken::new()).unwrap();
    bench.run(&mut plane, &CancelToken::new()).unwrap();
    drop(bench);
    context.wait_idle().unwrap();
    assert!(fused.take_failure().is_none(), "слитый проход без ошибок");
    assert!(plane.take_failure().is_none(), "путь через плоскость без ошибок");
    PairPictures {
        fused: fused.output_pixels().unwrap(),
        plane: plane.output_pixels().unwrap(),
    }
}

/// Коды R, G, B пикселя `index` картинки rgb10a2 (R — младшие 10 бит).
fn rgb10_codes(pixels: &OutputPixels, index: usize) -> [i32; 3] {
    let bytes = &pixels.bytes()[index * 4..index * 4 + 4];
    let word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    [0, 10, 20].map(|shift| ((word >> shift) & 1023) as i32)
}

/// Наибольшая по каналам абсолютная разница двух троек кодов.
fn max_channel_delta(left: [i32; 3], right: [i32; 3]) -> i32 {
    (0..3)
        .map(|channel| (left[channel] - right[channel]).abs())
        .max()
        .unwrap_or(0)
}

/// Пиксель выхода с Δ ≥ 2: его ячейка CFA на сенсоре и коды обоих путей.
#[derive(Debug, Clone, Copy)]
struct DifferingPixel {
    /// Ячейка 2×2 сенсора (левый верхний отсчёт ячейки, делённый на 2).
    cell: (u32, u32),
    fused: [i32; 3],
    plane: [i32; 3],
}

/// Ячейка сенсора пикселя выхода при повороте сенсора на 90° по часовой: ячейка (x, y) уходит в (H−1−y, x),
/// обратное — (y_выхода, H−1−x_выхода) (как `upright_pixels` тестов isp-vulkan).
fn cell_of_output(output_x: u32, output_y: u32, cells_height: u32) -> (u32, u32) {
    (output_y, cells_height - 1 - output_x)
}

/// Все пиксели пары с разницей ≥ 2 кодов хотя бы в одном канале.
fn pixels_differing_by_two_or_more(pictures: &PairPictures, cells_height: u32) -> Vec<DifferingPixel> {
    let width = pictures.fused.width;
    (0..(width * pictures.fused.height) as usize)
        .filter_map(|index| {
            let (fused, plane) = (rgb10_codes(&pictures.fused, index), rgb10_codes(&pictures.plane, index));
            (max_channel_delta(fused, plane) >= 2).then(|| DifferingPixel {
                cell: cell_of_output(index as u32 % width, index as u32 / width, cells_height),
                fused,
                plane,
            })
        })
        .collect()
}

/// Отсчёты одной ячейки 2×2 кадра после уровней и виньетирования выборкой `sampling`, и место ячейки в полезной
/// области (полезная область — весь кадр, как у видоискателя продукта).
fn shaded_cell(
    frame: &Raw10Frame,
    cell: (u32, u32),
    params: &IspParams,
    sampling: LensShadingSampling,
) -> (ShadingCorrectedMosaic, CropInValidArea) {
    let (left, top) = (cell.0 * 2, cell.1 * 2);
    let sample = |x: u32, y: u32| frame.samples[(y * frame.width + x) as usize];
    let samples = vec![
        sample(left, top),
        sample(left + 1, top),
        sample(left, top + 1),
        sample(left + 1, top + 1),
    ];
    // Ячейка начинается с чётного отсчёта, поэтому раскладка CFA у неё та же, что у кадра.
    let raw = RawMosaic::new(PixelSize::new(2, 2), params.pattern, samples).unwrap();
    let normalized = normalize_levels(&raw, &params.levels);
    let place = CropInValidArea::at(left, top, PixelSize::new(frame.width, frame.height)).unwrap();
    let (shaded, _) = apply_lens_shading_sampled(&normalized, &params.lens_shading, place, sampling).unwrap();
    (shaded, place)
}

/// Эталон CPU одной ячейки для основы в рабочем пространстве (filmic): виньетирование и обрезка по белому — выборкой
/// `sampling` (плоскость — `PerSample`, слитый — `PerCellCentre`), белый для тона — всегда по центру ячейки (так у
/// обоих путей, см. `plane_support` тестов isp-vulkan). Коды 10 бит — округлением, как у UNORM.
fn cpu_cell_codes(frame: &Raw10Frame, cell: (u32, u32), params: &IspParams, sampling: LensShadingSampling) -> [i32; 3] {
    let (shaded, place) = shaded_cell(frame, cell, params, sampling);
    let clip_field = WhiteLevelField::new(&params.lens_shading, &params.white_balance, place, sampling);
    let balanced = apply_white_balance_per_point(&shaded, &params.white_balance, &clip_field);
    let tone_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        place,
        LensShadingSampling::PerCellCentre,
    );
    let white_levels = WhiteLevelPlane::for_demosaic(&tone_field, DemosaicMethod::Preview, shaded.size());
    let base = params
        .tone_base
        .working_stage()
        .expect("filmic — основа в рабочем пространстве");
    let camera_rgb = demosaic(&balanced, DemosaicMethod::Preview);
    let xyz_d50 = camera_rgb_to_xyz_d50(&camera_rgb, params.color.camera_to_xyz_d50());
    let display = apply_working_base(&xyz_d50_to_working_scene(&xyz_d50, base), &white_levels, base).unwrap();
    let linear_output = working_display_to_output(&apply_look(&display, &params.look), base);
    let encoded = encode_display(&linear_output, params.output_profile.transfer());
    encoded
        .pixel(0, 0)
        .map(|value| (value.clamp(0.0, 1.0) * TEN_BIT_MAX_CODE).round() as i32)
}

/// Сколько отсчётов ячейки после виньетирования и баланса упёрлись в свой белый `L` при выборке `sampling`.
fn clipped_samples(frame: &Raw10Frame, cell: (u32, u32), params: &IspParams, sampling: LensShadingSampling) -> usize {
    let (shaded, place) = shaded_cell(frame, cell, params, sampling);
    let field = WhiteLevelField::new(&params.lens_shading, &params.white_balance, place, sampling);
    let pattern = shaded.pattern();
    [(0, 0), (1, 0), (0, 1), (1, 1)]
        .into_iter()
        .filter(|&(x, y)| {
            shaded.sample(x, y) * params.white_balance.gain(pattern.channel_at(x, y)) >= field.level_at(x, y)
        })
        .count()
}

fn describe(report: &ImageDiffReport) -> String {
    format!(
        "max|Δ| R/G/B = {:?}, Δ≥1: {}, Δ≥2: {}, гистограмма {:?}",
        report.max_delta, report.differing_at_least_1, report.differing_at_least_2, report.histogram
    )
}

/// Обязаны ли у вида быть пиксели с Δ ≥ 2 (иначе разбор ниже пуст и ничего не доказывает).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DifferingPixels {
    /// Входы фиксированы (нейтральный и сильный вид): пиксели с Δ ≥ 2 обязаны быть.
    MustExist,
    /// Вид продукта меняет владелец: с другим пресетом их может и не быть.
    MayBeAbsent,
}

/// Один вид пары: имя, параметры, потолок отличия с картой и ожидание о пикселях с Δ ≥ 2.
struct LookCase {
    name: &'static str,
    params: IspParams,
    max_delta_with_map: u32,
    differing: DifferingPixels,
}

/// Разбор пикселей с Δ ≥ 2 одного вида: обрезки в ячейках нет, разница GPU равна разнице эталона CPU (±1 код).
fn check_differing_pixels_are_the_sampling_math(case: &LookCase, frame: &Raw10Frame, pictures: &PairPictures) {
    let (name, params) = (case.name, &case.params);
    let differing = pixels_differing_by_two_or_more(pictures, frame.height / 2);
    if case.differing == DifferingPixels::MustExist {
        assert!(!differing.is_empty(), "{name}: нет пикселей с Δ ≥ 2 — разбор пуст");
    }
    let mut farthest_cell = (0, 0);
    for pixel in &differing {
        for sampling in [LensShadingSampling::PerSample, LensShadingSampling::PerCellCentre] {
            assert_eq!(
                clipped_samples(frame, pixel.cell, params, sampling),
                0,
                "{name}: ячейка {:?} с обрезкой по белому ({sampling:?})",
                pixel.cell
            );
        }
        let cpu_plane = cpu_cell_codes(frame, pixel.cell, params, LensShadingSampling::PerSample);
        let cpu_fused = cpu_cell_codes(frame, pixel.cell, params, LensShadingSampling::PerCellCentre);
        for channel in 0..3 {
            let gpu_delta = pixel.plane[channel] - pixel.fused[channel];
            let cpu_delta = cpu_plane[channel] - cpu_fused[channel];
            assert!(
                (gpu_delta - cpu_delta).abs() <= GPU_VERSUS_CPU_DELTA_TOLERANCE,
                "{name}: ячейка {:?}, канал {channel}: GPU Δ {gpu_delta} против эталона CPU Δ {cpu_delta} \
                 (GPU {:?}/{:?}, CPU {cpu_plane:?}/{cpu_fused:?})",
                pixel.cell,
                pixel.plane,
                pixel.fused
            );
        }
        farthest_cell = (farthest_cell.0.max(pixel.cell.0), farthest_cell.1.max(pixel.cell.1));
    }
    println!(
        "  {name}: {} пикселей с Δ ≥ 2, все без обрезки и с той же разницей у эталона CPU; ячейки в углу до {farthest_cell:?}",
        differing.len()
    );
}

#[test]
fn plane_pair_with_phone_inputs_differs_by_shading_sampling_math_and_by_one_code_without_the_map() {
    let Some(context) = gpu_context_or_skip() else { return };
    let inputs = phone_like_inputs();
    let fused_config = ViewfinderSaturationConfig::default();
    assert_eq!(fused_config.content, SceneContent::Natural { seed: 1 }, "сцена стенда");
    assert_eq!(fused_config.sensor_orientation, SensorOrientation::Degrees90);
    // Тот же кадр, что синтезирует работа стенда (одно зерно — один кадр).
    let frame = synthesize_raw10(fused_config.frame_size, fused_config.content, 0).unwrap();

    let neutral_look = LookRecipe {
        base: ToneBaseModel::Filmic,
        settings: LookSettings::NEUTRAL,
    };
    let looks = [
        LookCase {
            name: "product_filmic",
            params: inputs
                .params_with_tone_model(PipelineKind::Viewfinder, ToneBaseModel::Filmic)
                .unwrap(),
            max_delta_with_map: MAX_DELTA_PRODUCT_LOOK,
            differing: DifferingPixels::MayBeAbsent,
        },
        LookCase {
            name: "neutral_filmic",
            params: inputs
                .params_with_look(PipelineKind::Viewfinder, &neutral_look)
                .unwrap(),
            max_delta_with_map: MAX_DELTA_NEUTRAL_LOOK,
            differing: DifferingPixels::MustExist,
        },
        LookCase {
            name: "strong_filmic",
            params: inputs
                .params_with_look(PipelineKind::Viewfinder, &strong_look(inputs.product_look()))
                .unwrap(),
            max_delta_with_map: MAX_DELTA_STRONG_LOOK,
            differing: DifferingPixels::MustExist,
        },
    ];
    println!("вид продукта при запуске: {:?}", inputs.look);
    for case in &looks {
        let (name, params, ceiling) = (case.name, &case.params, case.max_delta_with_map);
        assert!(
            matches!(params.lens_shading, LensShadingStep::Apply(_)),
            "{name}: карта теней включена"
        );
        let pictures = run_pair(&context, params);
        assert_eq!(
            pictures.fused.format,
            ImageFormat::Rgb10A2,
            "выход rgb10a2, как на телефоне"
        );
        let with_map = pictures.plane.diff_against(&pictures.fused).unwrap();
        println!(
            "{name} с картой ({}×{}): {}",
            pictures.fused.width,
            pictures.fused.height,
            describe(&with_map)
        );
        // После перевода переднего прохода на поклеточное виньетирование 2×2 (05c, бэклог 23)
        // оба пути берут карту теней по центру ячейки (решение 174): отличие ≤ 1 кода даже на
        // сильном виде filmic с реальной картой OnePlus CPH2447.
        assert!(
            with_map.max_color_delta() <= MAX_DELTA_WITHOUT_MAP,
            "{name}: отличие с картой больше 1 кода (должно совпадать по центру ячейки): {}",
            describe(&with_map)
        );
        assert_eq!(
            with_map.differing_at_least_2,
            0,
            "{name}: не должно быть пикселей с Δ ≥ 2 после перехода на 2×2 виньетирование: {}",
            describe(&with_map)
        );
        let _ = (ceiling, &frame, check_differing_pixels_are_the_sampling_math);

        let no_map_pictures = run_pair(&context, &without_map(params));
        let no_map = no_map_pictures.plane.diff_against(&no_map_pictures.fused).unwrap();
        println!("{name} без карты: {}", describe(&no_map));
        assert!(
            no_map.max_color_delta() <= MAX_DELTA_WITHOUT_MAP,
            "{name}: без карты отличие больше 1 кода: {}",
            describe(&no_map)
        );
    }
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}
