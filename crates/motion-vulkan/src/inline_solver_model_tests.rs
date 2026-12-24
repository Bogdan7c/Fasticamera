//! Разбор выбора модели (`model_f_test`) шейдера `tile_solve_homography.comp` на известных плитках.
//!
//! Решатель запускается напрямую: плитки кладутся в буфер итога LK, а его F-отношение и RSS гомографии сверяются с
//! эталоном на процессоре в `f64`. Эталон не повторяет перебор троек и IRLS: для каждого набора плиток заранее известно,
//! какие из них согласные, и по ним решаются обычные взвешенные МНК (веса у всех плиток равны).
//!
//! Те же тесты обязаны проходить на видеокарте телефона: `scripts/device-solver-check.sh`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

use camera_contract::geometry::PixelSize;
use camera_motion::TargetToReference;
use camera_motion::image_align::MosaicOrigin;
use camera_motion::image_align::linear_solve::solve_normal_equations;
use gpu_vulkan::compute::{BindingWrite, ComputePipeline, WorkgroupCount};
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::validation::ValidationMode;

use crate::inline_pipelines::InlinePipelines;
use crate::inline_state::InlineAnchorMode;
use crate::inline_uniforms::{
    InlineAlignDiagnostics, InlineAlignModel, SOLVE_DIAG_BYTES, SOLVE_UNIFORM_BYTES, SolveUniformInput,
    decode_solve_diagnostics, encode_solve_uniforms, inline_model_f_threshold, inline_preview_align_config,
};
use crate::layout::PyramidLayout;
use crate::uniforms::TILE_RESULT_BYTES;

/// Мозаика превью теста: плоскость совмещения 1920×1080, самый мелкий уровень пирамиды 480×270 (шаг 4 px).
const MOSAIC: (u32, u32) = (1920, 1080);
/// Сетка плиток 6×4.
const TILES: usize = 24;
/// Центр и полуразмах нормировки координат решателя для [`MOSAIC`], px.
const CENTER: (f64, f64) = (960.0, 540.0);
const HALF_EXTENT: f64 = 960.0;
/// Статус сошедшейся плитки и плитки без фактуры (слово `status` итога LK).
const CONVERGED: u32 = 0;
const NO_TEXTURE: u32 = 5;
/// Допуск ожидаемой ошибки: заведомо широкий (тест про выбор модели) и заведомо недостижимый (ниже шумового пола —
/// решатель отвергает любую подгонку).
const ACCEPTING_TOLERANCE_PX: f64 = 50.0;
const REJECTING_TOLERANCE_PX: f64 = 0.001;
/// Боевой режим опоры (скользящий ключевой кадр на видеокарте): у решателя это свой путь записи итога.
const SLIDING_KEYFRAME: InlineAnchorMode = InlineAnchorMode::GpuSlidingKeyframe {
    promote_kf_candidate: false,
    rebase_corner_drift_px: 0.0,
    cur_exposure_product: 1.0,
};

/// Центр плитки в пикселях плоскости — той же целочисленной разбивкой самого мелкого уровня, что и в шейдере.
fn tile_center(tile: usize) -> (f64, f64) {
    let (column, row) = (tile % 6, tile / 6);
    let x = 0.5 * ((column * 480 / 6) + ((column + 1) * 480 / 6)) as f64 * 4.0;
    let y = 0.5 * ((row * 270 / 4) + ((row + 1) * 270 / 4)) as f64 * 4.0;
    (x, y)
}

/// Эталон F-теста по заданному набору согласных плиток.
struct ReferenceFTest {
    f_ratio: f64,
    rss_perspective_px2: f64,
}

/// Взвешенный МНК (веса равны) с первыми `SIZE` параметрами поправки; остальные — ноли.
fn fit<const SIZE: usize>(points: &[[f64; 4]]) -> [f64; 8] {
    let mut matrix = [[0.0; SIZE]; SIZE];
    let mut rhs = [0.0; SIZE];
    for &[x, y, dx, dy] in points {
        let (rx, ry) = (x + dx, y + dy);
        let rows = [
            ([x, y, 1.0, 0.0, 0.0, 0.0, -x * rx, -y * rx], dx),
            ([0.0, 0.0, 0.0, x, y, 1.0, -x * ry, -y * ry], dy),
        ];
        for (row, value) in rows {
            for i in 0..SIZE {
                rhs[i] += row[i] * value;
                for j in 0..SIZE {
                    matrix[i][j] += row[i] * row[j];
                }
            }
        }
    }
    let solution = solve_normal_equations(&matrix, &rhs).expect("система эталона невырождена");
    let mut parameters = [0.0; 8];
    parameters[..SIZE].copy_from_slice(&solution);
    parameters
}

/// Сумма квадратов остатков поправки, px².
fn sum_of_squares(parameters: &[f64; 8], points: &[[f64; 4]]) -> f64 {
    let [a11, a12, tx, a21, a22, ty, g, h] = *parameters;
    points
        .iter()
        .map(|&[x, y, dx, dy]| {
            let w = g * x + h * y + 1.0;
            let px = ((1.0 + a11) * x + a12 * y + tx) / w;
            let py = (a21 * x + (1.0 + a22) * y + ty) / w;
            let (ex, ey) = (dx - (px - x), dy - (py - y));
            HALF_EXTENT * HALF_EXTENT * (ex * ex + ey * ey)
        })
        .sum()
}

/// F-отношение и RSS гомографии по всем плиткам `offsets`, кроме перечисленных в `outliers`.
fn reference(offsets: &[[f32; 2]], outliers: &[usize], noise_floor_px: f64) -> ReferenceFTest {
    let points: Vec<[f64; 4]> = offsets
        .iter()
        .enumerate()
        .filter(|(tile, _)| !outliers.contains(tile))
        .map(|(tile, offset)| {
            let (x, y) = tile_center(tile);
            [
                (x - CENTER.0) / HALF_EXTENT,
                (y - CENTER.1) / HALF_EXTENT,
                f64::from(offset[0]) / HALF_EXTENT,
                f64::from(offset[1]) / HALF_EXTENT,
            ]
        })
        .collect();
    let rss_affine = sum_of_squares(&fit::<6>(&points), &points);
    let rss_perspective = sum_of_squares(&fit::<8>(&points), &points);
    let free_degrees = (2 * points.len()) as f64 - 8.0;
    let variance = (rss_perspective / free_degrees).max(0.5 * noise_floor_px * noise_floor_px);
    ReferenceFTest {
        f_ratio: 0.5 * (rss_affine - rss_perspective) / variance,
        rss_perspective_px2: rss_perspective,
    }
}

/// Слой проверок Vulkan для этих тестов.
///
/// На телефоне простому исполняемому файлу слой недоступен (он едет только внутри APK), а тесты нужны именно там:
/// компилятор шейдеров Adreno уже ошибался в этом решателе, и на ПК такая ошибка не видна. Правильность самих вызовов
/// Vulkan проверяет прогон на ПК.
fn solver_validation() -> ValidationMode {
    if cfg!(target_os = "android") {
        ValidationMode::Disabled
    } else {
        ValidationMode::FULL
    }
}

/// Решатель на своих буферах: пайплайн боевой, плитки — заданные тестом.
struct SolverRig {
    context: GpuContext,
    pipelines: InlinePipelines,
}

impl SolverRig {
    /// `None` — видеокарты нет и пропуск разрешён переменной окружения (как в интеграционных тестах крейта).
    fn new_or_skip() -> Option<Self> {
        const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
        let context = match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, solver_validation())) {
            Ok(context) => context,
            Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
                eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
                return None;
            }
            Err(error) => panic!("GPU недоступен: {error}. {SKIP_ENV}=1 — пропустить осознанно"),
        };
        let pipelines = InlinePipelines::new(&context, 1).unwrap();
        Some(Self { context, pipelines })
    }

    /// Один прогон решателя по плиткам `offsets`; плитки с номером от `usable` помечены как плитки без фактуры.
    fn solve(&mut self, offsets: &[[f32; 2]; TILES], usable: usize) -> InlineAlignDiagnostics {
        self.solve_within(offsets, usable, ACCEPTING_TOLERANCE_PX, SLIDING_KEYFRAME)
    }

    /// То же с заданным допуском ожидаемой ошибки и режимом опоры.
    fn solve_within(
        &mut self,
        offsets: &[[f32; 2]; TILES],
        usable: usize,
        alignment_tolerance_px: f64,
        anchor_mode: InlineAnchorMode,
    ) -> InlineAlignDiagnostics {
        let context = &self.context;
        let config = inline_preview_align_config(PixelSize::new(MOSAIC.0, MOSAIC.1));
        let layout = PyramidLayout::new(MOSAIC.0, MOSAIC.1, MosaicOrigin::BUFFER_CORNER, &config).unwrap();
        let uniforms = encode_solve_uniforms(&SolveUniformInput {
            layout: &layout,
            config: &config,
            seed: &TargetToReference::translation(0.0, 0.0),
            eval_point_preview: CENTER,
            alignment_tolerance_px,
            gyro_fallback_allowed: true,
            anchor_origin_cells: [0, 0],
            patch_fused_enabled: false,
            anchor_mode,
        });

        // Итог плитки — 8 слов: сдвиг (2), яркость (2), наклон (2), вес, статус.
        let mut tile_bytes = Vec::with_capacity(TILES * TILE_RESULT_BYTES);
        for (tile, offset) in offsets.iter().enumerate() {
            for value in [offset[0], offset[1], 1.0, 0.0, 0.0, 0.0, 1.0] {
                tile_bytes.extend_from_slice(&value.to_le_bytes());
            }
            let status = if tile < usable { CONVERGED } else { NO_TEXTURE };
            tile_bytes.extend_from_slice(&status.to_le_bytes());
        }

        let buffer = |size, usage| HostBuffer::new(context, size, usage).unwrap();
        let mut tiles = buffer(tile_bytes.len() as u64, HostBufferUsage::ReadOnlyStorage);
        tiles.write_bytes(0, &tile_bytes).unwrap();
        let mut params = buffer(SOLVE_UNIFORM_BYTES, HostBufferUsage::UniformParameters);
        params.write_bytes(0, &uniforms).unwrap();
        let fused = buffer(17 * 16, HostBufferUsage::UniformAndStorage);
        let diag = buffer(SOLVE_DIAG_BYTES, HostBufferUsage::ReadWriteStorage);
        // Опора действительна и стоит в начале координат: три строки «ключ → опора» и `origin_and_valid.z = 1`.
        let mut anchor = buffer(80, HostBufferUsage::ReadWriteStorage);
        let mut anchor_bytes = [0_u8; 80];
        for offset in [0, 20, 40] {
            anchor_bytes[offset..offset + 4].copy_from_slice(&1.0_f32.to_le_bytes());
        }
        anchor_bytes[56..60].copy_from_slice(&1_i32.to_le_bytes());
        anchor.write_bytes(0, &anchor_bytes).unwrap();

        let pipeline: &mut ComputePipeline = &mut self.pipelines.tile_solve_homography;
        let resources = [
            tiles.binding(),
            params.binding(),
            fused.storage_binding().unwrap(),
            diag.binding(),
            anchor.binding(),
        ];
        let writes: Vec<BindingWrite> = (0_u32..)
            .zip(resources)
            .map(|(binding, resource)| BindingWrite { binding, resource })
            .collect();
        pipeline.bind(0, &writes).unwrap();
        run_one_shot_blocking(context, |command_buffer| {
            pipeline.record_dispatch(command_buffer, 0, &[], WorkgroupCount { x: 1, y: 1, z: 1 })?;
            diag.record_compute_write_to_host_read(command_buffer);
            Ok(())
        })
        .unwrap();
        pipeline.release_slot_after_fence(0).unwrap();
        let bytes = diag.read_bytes(0, SOLVE_DIAG_BYTES as usize).unwrap();
        let report = context.validation_report();
        assert_eq!(report.errors, 0, "ошибки validation: {report:?}");
        decode_solve_diagnostics(&bytes).unwrap()
    }
}

/// Гомография над шумом: перспектива поля видна ясно.
const PERSPECTIVE_FIELD: [[f32; 2]; TILES] = [
    [1.64, -2.78],
    [2.90, -2.28],
    [2.78, -1.78],
    [3.40, -1.12],
    [1.69, -1.73],
    [0.30, -0.75],
    [-0.33, -2.49],
    [1.53, -2.59],
    [2.61, -2.27],
    [3.18, -1.53],
    [2.46, -1.25],
    [1.14, -1.57],
    [0.26, -1.43],
    [1.24, -2.02],
    [2.47, -1.63],
    [2.71, -1.95],
    [2.97, -1.74],
    [2.40, -1.95],
    [-1.31, -0.03],
    [1.41, 0.31],
    [1.94, -0.07],
    [3.95, -0.79],
    [3.68, -1.67],
    [3.83, -1.03],
];
/// Чистый сдвиг с крупинкой масштаба и шумом: перспективы нет.
const AFFINE_FIELD: [[f32; 2]; TILES] = [
    [2.12, -2.53],
    [2.94, -1.91],
    [2.88, -2.72],
    [3.21, -2.40],
    [3.26, -2.02],
    [4.05, -2.76],
    [2.42, -2.49],
    [2.41, -2.36],
    [2.65, -2.14],
    [3.04, -2.22],
    [3.81, -2.21],
    [3.91, -2.52],
    [2.25, -1.69],
    [2.55, -2.01],
    [3.10, -1.50],
    [3.20, -1.47],
    [3.81, -1.80],
    [3.89, -1.62],
    [2.35, -1.86],
    [2.47, -1.30],
    [2.49, -1.60],
    [2.98, -1.50],
    [3.67, -1.29],
    [4.21, -1.27],
];
/// Два раунда дожима: после первой подгонки набор согласных меняется, и F первого раунда лежит по другую сторону порога.
#[allow(clippy::approx_constant, reason = "это сдвиги плиток в пикселях, а не π")]
const TWO_ROUND_FIELD: [[f32; 2]; TILES] = [
    [2.60, -2.27],
    [2.24, -2.50],
    [3.03, -2.84],
    [3.40, -2.76],
    [3.97, -2.90],
    [4.78, -2.99],
    [2.56, -2.18],
    [3.60, -3.40],
    [2.95, -2.07],
    [3.31, -3.65],
    [3.96, -2.23],
    [4.22, -2.31],
    [2.92, -2.06],
    [2.77, -2.01],
    [3.14, -1.81],
    [3.09, -1.78],
    [3.72, -1.81],
    [3.09, -1.78],
    [3.62, -2.30],
    [3.02, -1.73],
    [2.80, -1.86],
    [3.14, -1.63],
    [3.39, -1.64],
    [4.08, -1.42],
];
/// Плитки, не согласные с поправкой первого и последнего раунда [`TWO_ROUND_FIELD`].
const FIRST_ROUND_OUTLIERS: &[usize] = &[7];
const LAST_ROUND_OUTLIERS: &[usize] = &[];

/// Шейдер считает в `f32` и по тем же суммам, что эталон: расхождение — доли процента плюс запас вблизи нуля.
fn assert_matches_reference(diag: &InlineAlignDiagnostics, expected: &ReferenceFTest) {
    let test = diag.model_f_test.expect("F-тест считался");
    let f_tolerance = 0.03 * expected.f_ratio.abs() + 0.1;
    assert!(
        (f64::from(test.f_ratio) - expected.f_ratio).abs() <= f_tolerance,
        "F шейдера {} против эталона {}",
        test.f_ratio,
        expected.f_ratio
    );
    let rss_tolerance = 0.01 * expected.rss_perspective_px2;
    assert!(
        (f64::from(test.rss_perspective_px2) - expected.rss_perspective_px2).abs() <= rss_tolerance,
        "RSS шейдера {} против эталона {}",
        test.rss_perspective_px2,
        expected.rss_perspective_px2
    );
}

#[test]
fn the_solver_reports_the_f_ratio_and_rss_that_chose_the_model() {
    let Some(mut rig) = SolverRig::new_or_skip() else {
        return;
    };
    let noise_floor_px = inline_preview_align_config(PixelSize::new(MOSAIC.0, MOSAIC.1)).residual_noise_floor_px;
    let threshold = inline_model_f_threshold();

    for (field, model) in [
        (&PERSPECTIVE_FIELD, InlineAlignModel::Perspective),
        (&AFFINE_FIELD, InlineAlignModel::Affine),
    ] {
        let diag = rig.solve(field, TILES);
        let expected = reference(field, &[], noise_floor_px);
        assert_eq!(diag.model, model);
        assert_eq!(diag.inlier_tiles as usize, TILES);
        assert_eq!(expected.f_ratio >= threshold, model == InlineAlignModel::Perspective);
        assert_matches_reference(&diag, &expected);

        // Второй путь записи итога (опору ведёт процессор) отдаёт те же числа.
        let legacy = rig.solve_within(field, TILES, ACCEPTING_TOLERANCE_PX, InlineAnchorMode::LegacyCpuOrigin);
        assert_eq!(legacy.model, model);
        assert_eq!(legacy.model_f_test, diag.model_f_test);
    }
}

#[test]
fn after_a_refit_round_the_reported_numbers_are_those_of_the_last_decision() {
    let Some(mut rig) = SolverRig::new_or_skip() else {
        return;
    };
    let noise_floor_px = inline_preview_align_config(PixelSize::new(MOSAIC.0, MOSAIC.1)).residual_noise_floor_px;
    let threshold = inline_model_f_threshold();
    let first = reference(&TWO_ROUND_FIELD, FIRST_ROUND_OUTLIERS, noise_floor_px);
    let last = reference(&TWO_ROUND_FIELD, LAST_ROUND_OUTLIERS, noise_floor_px);
    // Набор обязан различать раунды, иначе тест не заметил бы записанное «не то» F.
    assert!(
        (first.f_ratio >= threshold) != (last.f_ratio >= threshold),
        "F раундов {} и {} по одну сторону порога",
        first.f_ratio,
        last.f_ratio
    );

    let diag = rig.solve(&TWO_ROUND_FIELD, TILES);

    assert_eq!(diag.inlier_tiles as usize, TILES - LAST_ROUND_OUTLIERS.len());
    let expected_model = if last.f_ratio >= threshold {
        InlineAlignModel::Perspective
    } else {
        InlineAlignModel::Affine
    };
    assert_eq!(diag.model, expected_model);
    assert_matches_reference(&diag, &last);
}

#[test]
fn without_an_f_test_the_solver_reports_nothing_even_after_a_frame_that_had_one() {
    let Some(mut rig) = SolverRig::new_or_skip() else {
        return;
    };
    assert!(rig.solve(&PERSPECTIVE_FIELD, TILES).model_f_test.is_some());

    // Семь годных плиток: для гомографии мало (нужно 8), аффинная подгонка принята без F-теста.
    let few = rig.solve(&AFFINE_FIELD, 7);
    assert_eq!(few.model, InlineAlignModel::Affine);
    assert_eq!(few.model_f_test, None);

    // Четыре плитки: полной подгонки нет вовсе, решает чистый перенос.
    let translation = rig.solve(&AFFINE_FIELD, 4);
    assert_eq!(translation.model, InlineAlignModel::Translation);
    assert_eq!(translation.model_f_test, None);

    // F посчитан, но подгонка отвергнута по ожидаемой ошибке: модели нет — нет и чисел её выбора.
    let rejected = rig.solve_within(&PERSPECTIVE_FIELD, TILES, REJECTING_TOLERANCE_PX, SLIDING_KEYFRAME);
    assert_eq!(rejected.model, InlineAlignModel::None);
    assert_eq!(rejected.model_f_test, None);

    // Ни одной годной плитки: отказ.
    let nothing = rig.solve(&AFFINE_FIELD, 0);
    assert_eq!(nothing.model, InlineAlignModel::None);
    assert_eq!(nothing.model_f_test, None);
}
