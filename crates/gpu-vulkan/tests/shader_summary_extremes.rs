//! Поля «максимум» и «минимум» механизма «сводка шейдера» и слова стадии заголовка на реальном GPU (RADV, полная
//! validation). Эталон — CPU-перебор единиц выхода по прямоугольнику каждой зоны (`SummaryZoneMap`).
//!
//! Проверяется результат, а не вызов: сумма вместо максимума (или наоборот), не раскодированный «минимум», потерянное
//! слово стадии, перепутанные зоны или суммы соседнего поля, испорченные максимумом, дают другие числа.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod common;

use common::{assert_no_validation_errors, gpu_context_or_skip};
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::shader_summary::{
    GroupCount2d, ShaderSummaryBuffers, SummaryActivation, SummaryCollect, SummaryDispatchShape, SummaryError,
    SummaryFieldKind, SummaryFields, SummaryGrid, SummaryReadout, SummaryStageWords, SummaryZoneMap, UnitExtent,
};
use gpu_vulkan::shaders::blobs;

const GROUP_WIDTH: u32 = 8;
const GROUP_HEIGHT: u32 = 4;
/// Предел поля «минимум» (зеркало `TEST_MIN_CAP` в `test_shader_summary_extremes.comp`).
const MIN_CAP: u32 = 50;
/// Число полей шейдера и их имена/виды (зеркало шейдера; маска `0xEu` = поля 1, 2, 3 копятся максимумом).
static FIELD_NAMES: [&str; 4] = ["count_sum", "peak_max", "floor_min", "stage_word_max"];
static FIELD_KINDS: [SummaryFieldKind; 4] = [
    SummaryFieldKind::Sum,
    SummaryFieldKind::Max,
    SummaryFieldKind::MinAtMost { cap: MIN_CAP },
    SummaryFieldKind::Max,
];
/// Слово стадии 0, которое шейдер обязан вернуть в поле 3 (число с «неудобными» битами: проверка побитной доставки).
const STAGE_WORD_0: u32 = 0x00C0_FFEE;

/// Вклады единицы выхода `(x, y)` в поля 1 и 2 — зеркало `main()` шейдера.
fn peak_contribution(x: u32, y: u32) -> u32 {
    x + 2 * y + 1
}

fn floor_contribution(x: u32, y: u32) -> u32 {
    (x + y) / 2
}

/// Эталон зоны: `[площадь, наибольший пик, наименьший пол (не больше предела), слово стадии]`.
fn reference_zone(map: &SummaryZoneMap, column: u32, row: u32) -> [u32; 4] {
    let rect = map.zone_rect(column, row).unwrap();
    let (mut count, mut peak, mut floor) = (0_u32, 0_u32, MIN_CAP);
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            count += 1;
            peak = peak.max(peak_contribution(x, y));
            floor = floor.min(floor_contribution(x, y));
        }
    }
    [count, peak, floor, STAGE_WORD_0]
}

fn shape_for(output: (u32, u32)) -> SummaryDispatchShape {
    SummaryDispatchShape::new(
        GroupCount2d {
            x: output.0.div_ceil(GROUP_WIDTH),
            y: output.1.div_ceil(GROUP_HEIGHT),
        },
        UnitExtent {
            width: GROUP_WIDTH,
            height: GROUP_HEIGHT,
        },
        UnitExtent {
            width: output.0,
            height: output.1,
        },
    )
    .unwrap()
}

fn gpu_error(error: SummaryError) -> GpuError {
    GpuError::InvalidState {
        what: error.to_string(),
    }
}

/// Один кадр: begin (с заданными словами стадии) → dispatch → end → сбор.
fn run_frame(
    context: &GpuContext,
    output: (u32, u32),
    grid: SummaryGrid,
    stage_words: SummaryStageWords,
) -> (SummaryZoneMap, SummaryReadout) {
    let local = LocalSize::new(GROUP_WIDTH, GROUP_HEIGHT).unwrap();
    let mut pipeline = ComputePipeline::new(
        context,
        &ComputePipelineDesc {
            label: "test-shader-summary-extremes",
            spirv: blobs::TEST_SHADER_SUMMARY_EXTREMES_COMP,
            bindings: &[BindingKind::ReadWriteStorageBuffer],
            push_constant_bytes: 8,
            specialization: &[],
            frame_slots: 1,
        },
    )
    .unwrap();
    let fields = SummaryFields::with_kinds(&FIELD_NAMES, &FIELD_KINDS).unwrap();
    assert_eq!(
        fields.max_field_mask(),
        0xE,
        "маска Rust совпадает с `SHADER_SUMMARY_MAX_FIELD_MASK` шейдера"
    );
    let mut buffers = ShaderSummaryBuffers::new(context, 1, fields).unwrap();
    pipeline
        .bind(
            0,
            &[BindingWrite {
                binding: 0,
                resource: buffers.binding(0).unwrap(),
            }],
        )
        .unwrap();
    let mut push = [0_u8; 8];
    push[..4].copy_from_slice(&output.0.to_ne_bytes());
    push[4..].copy_from_slice(&output.1.to_ne_bytes());
    let activation = SummaryActivation::Collect {
        grid,
        shape: shape_for(output),
    };
    run_one_shot_blocking(context, |command_buffer| {
        buffers
            .record_begin_with_stage_words(command_buffer, 0, activation, stage_words)
            .map_err(gpu_error)?;
        pipeline.record_dispatch(
            command_buffer,
            0,
            &push,
            WorkgroupCount::covering(output.0, output.1, local),
        )?;
        buffers.record_end(command_buffer, 0).map_err(gpu_error)
    })
    .unwrap();
    pipeline.release_slot_after_fence(0).unwrap();
    let mut readout = SummaryReadout::new();
    let SummaryCollect::Ready(map) = buffers.collect(0, &mut readout).unwrap() else {
        panic!("после записи сводка обязана быть готова");
    };
    (map, readout)
}

fn assert_every_zone_matches_the_reference(map: &SummaryZoneMap, readout: &SummaryReadout) {
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let zone = map.zone_index(column, row).unwrap();
            let expected = reference_zone(map, column, row);
            assert_eq!(
                readout.zone_fields(zone).unwrap(),
                &expected,
                "зона {column},{row}: [площадь, максимум, минимум (раскодированный), слово стадии]"
            );
        }
    }
}

#[test]
fn max_and_min_fields_equal_the_cpu_reference_next_to_an_untouched_sum_field() {
    let Some(context) = gpu_context_or_skip() else { return };
    // 100×60 при группах 8×4: 13×15 групп, сетка 5×4 не делит их без остатка — зоны разного размера.
    let stage_words = SummaryStageWords::from_words(&[STAGE_WORD_0]).unwrap();
    let (map, readout) = run_frame(&context, (100, 60), SummaryGrid::new(5, 4).unwrap(), stage_words);
    assert_eq!((map.columns(), map.rows()), (5, 4));
    assert_every_zone_matches_the_reference(&map, &readout);
    // Нетривиальность эталона: максимум не везде одинаков, минимум упирается в предел не везде.
    let peaks: std::collections::BTreeSet<u32> = (0..map.zone_count())
        .map(|zone| readout.zone_fields(zone).unwrap()[1])
        .collect();
    assert!(peaks.len() > 1, "эталон пика различает зоны: {peaks:?}");
    let floors: Vec<u32> = (0..map.zone_count())
        .map(|zone| readout.zone_fields(zone).unwrap()[2])
        .collect();
    assert!(
        floors.iter().any(|&floor| floor < MIN_CAP),
        "есть зона с минимумом ниже предела: {floors:?}"
    );
    // Зона, где ВСЕ значения выше предела, читается как сам предел (а не как 0 «перевёрнутого» накопителя).
    assert!(floors.contains(&MIN_CAP), "есть зона целиком выше предела: {floors:?}");
    assert_eq!(
        readout.field_total(0),
        Some(100 * 60),
        "сумма рядом с максимумом не пострадала"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn stage_words_reach_the_shader_bit_for_bit_and_change_with_the_header() {
    let Some(context) = gpu_context_or_skip() else { return };
    for word in [STAGE_WORD_0, 1, u32::MAX, 0x3F80_0000 /* биты 1.0f32 */] {
        let stage_words = SummaryStageWords::from_words(&[word]).unwrap();
        let (map, readout) = run_frame(&context, (40, 20), SummaryGrid::new(2, 2).unwrap(), stage_words);
        for zone in 0..map.zone_count() {
            assert_eq!(
                readout.zone_fields(zone).unwrap()[3],
                word,
                "слово {word:#x}, зона {zone}"
            );
        }
    }
    assert_no_validation_errors(&context);
}
