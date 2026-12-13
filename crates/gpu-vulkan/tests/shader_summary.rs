//! Механизм «сводка шейдера» на реальном GPU (RADV, полная validation): тестовый шейдер с известными вкладами нитей,
//! суммы по зонам сверяются ТОЧНО с CPU-эталоном по `SummaryZoneMap`.
//!
//! Проверяется результат, а не вызов: сломанная формула зоны, не обнулённые накопители, лишнее сложение или чтение
//! чужого слота дают другие числа.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале; хелперы вне #[test] clippy не считает тестовым кодом"
)]

mod common;

use common::{assert_no_validation_errors, gpu_context_or_skip};
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::shader_summary::{
    GroupCount2d, ShaderSummaryBuffers, SummaryActivation, SummaryBegin, SummaryCollect, SummaryDiscard,
    SummaryDispatchShape, SummaryError, SummaryFields, SummaryGrid, SummaryReadout, SummaryZoneMap, UnitExtent,
};
use gpu_vulkan::shaders::blobs;

/// Размер группы тестового шейдера (зеркало `local_size` в `test_shader_summary.comp`).
const GROUP_WIDTH: u32 = 8;
const GROUP_HEIGHT: u32 = 4;
/// Имена пяти полей тестового шейдера.
static TEST_FIELD_NAMES: [&str; 5] = ["unit_count", "x_sum", "mixed_sum", "sparse_sum", "always_zero"];

/// Вклады одной единицы выхода `(x, y)` по полям — зеркало `main()` тестового шейдера.
fn contribution(x: u32, y: u32) -> [u32; 5] {
    [1, x + 1, (y * 3 + x) % 7, if (x ^ y) & 7 == 0 { 5 } else { 0 }, 0]
}

/// CPU-эталон: суммы вкладов по прямоугольнику каждой зоны карты.
fn reference_sums(map: &SummaryZoneMap) -> Vec<[u64; 5]> {
    let mut sums = Vec::new();
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let rect = map.zone_rect(column, row).unwrap();
            let mut zone = [0_u64; 5];
            for y in rect.y0..rect.y1 {
                for x in rect.x0..rect.x1 {
                    for (total, value) in zone.iter_mut().zip(contribution(x, y)) {
                        *total += u64::from(value);
                    }
                }
            }
            sums.push(zone);
        }
    }
    sums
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

fn summary_error(error: SummaryError) -> GpuError {
    GpuError::InvalidState {
        what: error.to_string(),
    }
}

/// Стенд: пайплайн тестового шейдера + буферы сводки на 2 слота.
struct SummaryRig {
    context: GpuContext,
    pipeline: ComputePipeline,
    buffers: ShaderSummaryBuffers,
    readout: SummaryReadout,
}

impl SummaryRig {
    fn new(context: &GpuContext) -> Self {
        let local = LocalSize::new(GROUP_WIDTH, GROUP_HEIGHT).unwrap();
        local.validate_for_device(context).unwrap();
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "test-shader-summary",
                spirv: blobs::TEST_SHADER_SUMMARY_COMP,
                bindings: &[BindingKind::ReadWriteStorageBuffer],
                push_constant_bytes: 8,
                specialization: &[],
                frame_slots: 2,
            },
        )
        .unwrap();
        let buffers = ShaderSummaryBuffers::new(context, 2, SummaryFields::new(&TEST_FIELD_NAMES).unwrap()).unwrap();
        Self {
            context: context.clone(),
            pipeline,
            buffers,
            readout: SummaryReadout::new(),
        }
    }

    /// Один кадр слота: begin → dispatch → end, с ожиданием fence. Возвращает итог `record_begin`.
    fn run(&mut self, slot: usize, activation: SummaryActivation, output: (u32, u32)) -> SummaryBegin {
        let binding = self.buffers.binding(slot).unwrap();
        self.pipeline
            .bind(
                slot,
                &[BindingWrite {
                    binding: 0,
                    resource: binding,
                }],
            )
            .unwrap();
        let mut begin = None;
        let groups = WorkgroupCount::covering(output.0, output.1, LocalSize::new(GROUP_WIDTH, GROUP_HEIGHT).unwrap());
        let mut push = [0_u8; 8];
        push[..4].copy_from_slice(&output.0.to_ne_bytes());
        push[4..].copy_from_slice(&output.1.to_ne_bytes());
        run_one_shot_blocking(&self.context, |command_buffer| {
            begin = Some(
                self.buffers
                    .record_begin(command_buffer, slot, activation)
                    .map_err(summary_error)?,
            );
            self.pipeline.record_dispatch(command_buffer, slot, &push, groups)?;
            self.buffers.record_end(command_buffer, slot).map_err(summary_error)
        })
        .unwrap();
        self.pipeline.release_slot_after_fence(slot).unwrap();
        begin.unwrap()
    }

    fn collect(&mut self, slot: usize) -> SummaryCollect {
        self.buffers.collect(slot, &mut self.readout).unwrap()
    }

    /// Прочитанные суммы по зонам как `Vec<[u64; 5]>`.
    fn readout_sums(&self) -> Vec<[u64; 5]> {
        let map = self.readout.zone_map().unwrap();
        (0..map.zone_count())
            .map(|zone| {
                let fields = self.readout.zone_fields(zone).unwrap();
                let mut sums = [0_u64; 5];
                for (sum, value) in sums.iter_mut().zip(fields) {
                    *sum = u64::from(*value);
                }
                sums
            })
            .collect()
    }
}

#[test]
fn zone_sums_equal_the_cpu_reference_exactly_on_a_ragged_group_count() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    // 100×60: групп 13×15 (последняя колонка и строка обрезаны); сетка 5×4 не делит 13 и 15 без остатка.
    let output = (100, 60);
    let shape = shape_for(output);
    let grid = SummaryGrid::new(5, 4).unwrap();
    assert_eq!(
        rig.run(0, SummaryActivation::Collect { grid, shape }, output),
        SummaryBegin::Started
    );
    let SummaryCollect::Ready(map) = rig.collect(0) else {
        panic!("после записи сводка обязана быть готова");
    };
    assert_eq!((map.columns(), map.rows()), (5, 4));
    let expected = reference_sums(&map);
    assert_eq!(rig.readout_sums(), expected, "суммы по зонам не совпали с эталоном");
    // Нетривиальность эталона: поле 0 даёт площадь зоны, поле 4 всегда ноль, поле 3 не везде ноль.
    for (zone, sums) in expected.iter().enumerate() {
        assert_eq!(Some(sums[0]), map.zone_units(zone));
        assert_eq!(sums[4], 0);
    }
    assert!(expected.iter().any(|sums| sums[3] > 0));
    assert_eq!(rig.readout.field_total(0), Some(100 * 60));
    assert_no_validation_errors(&context);
}

#[test]
fn grid_larger_than_group_count_is_clamped_and_still_exact() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    // 20×6: 3×2 группы, запрошено 16×16 — эффективная сетка 3×2.
    let output = (20, 6);
    let grid = SummaryGrid::square(16).unwrap();
    rig.run(
        0,
        SummaryActivation::Collect {
            grid,
            shape: shape_for(output),
        },
        output,
    );
    let SummaryCollect::Ready(map) = rig.collect(0) else {
        panic!("сводка обязана быть готова");
    };
    assert_eq!((map.columns(), map.rows()), (3, 2));
    assert_eq!(rig.readout_sums(), reference_sums(&map));
    assert_no_validation_errors(&context);
}

#[test]
fn full_sixteen_by_sixteen_grid_is_exact() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    // 400×256: 50×64 групп, сетка 16×16 — все 256 зон.
    let output = (400, 256);
    rig.run(
        0,
        SummaryActivation::Collect {
            grid: SummaryGrid::square(16).unwrap(),
            shape: shape_for(output),
        },
        output,
    );
    let SummaryCollect::Ready(map) = rig.collect(0) else {
        panic!("сводка обязана быть готова");
    };
    assert_eq!(map.zone_count(), 256);
    assert_eq!(rig.readout_sums(), reference_sums(&map));
    assert_no_validation_errors(&context);
}

#[test]
fn full_thirty_two_by_thirty_two_grid_is_exact() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    // 640×512: 80×128 групп, сетка 32×32 (предел FR34) — все 1024 зоны, каждая с непустым прямоугольником.
    let output = (640, 512);
    rig.run(
        0,
        SummaryActivation::Collect {
            grid: SummaryGrid::square(32).unwrap(),
            shape: shape_for(output),
        },
        output,
    );
    let SummaryCollect::Ready(map) = rig.collect(0) else {
        panic!("сводка обязана быть готова");
    };
    assert_eq!(map.zone_count(), 1024);
    assert_eq!(rig.readout_sums(), reference_sums(&map));
    assert_eq!(
        rig.readout.field_total(0),
        Some(640 * 512),
        "зоны покрывают выход ровно один раз"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn header_with_zero_columns_makes_the_shader_do_nothing_and_leaves_cleared_accumulators() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    let output = (64, 32);
    let shape = shape_for(output);
    // Сначала включённый кадр: накопители непустые.
    rig.run(
        0,
        SummaryActivation::Collect {
            grid: SummaryGrid::square(4).unwrap(),
            shape,
        },
        output,
    );
    let mut raw = vec![0_u32; 256 * 5];
    rig.buffers.read_raw_accumulators_for_tests(0, &mut raw).unwrap();
    assert!(
        raw.iter().any(|&word| word != 0),
        "включённая сводка обязана что-то накопить"
    );
    // Тот же слот с заголовком «выключено»: накопители обнулены командой, шейдер ничего не добавил.
    assert_eq!(
        rig.run(0, SummaryActivation::DisabledInHeader, output),
        SummaryBegin::StartedAfterDiscardingUncollected,
        "несобранная сводка прошлого кадра вытеснена, и это видно"
    );
    rig.buffers.read_raw_accumulators_for_tests(0, &mut raw).unwrap();
    assert!(
        raw.iter().all(|&word| word == 0),
        "выключенный шейдер не имеет права писать"
    );
    assert_eq!(rig.collect(0), SummaryCollect::NothingPending);
    assert_eq!(rig.buffers.uncollected_discarded(), 1);
    assert_no_validation_errors(&context);
}

#[test]
fn consecutive_frames_in_one_slot_do_not_accumulate() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    let output = (96, 40);
    let activation = SummaryActivation::Collect {
        grid: SummaryGrid::new(4, 2).unwrap(),
        shape: shape_for(output),
    };
    rig.run(1, activation, output);
    let SummaryCollect::Ready(map) = rig.collect(1) else {
        panic!("сводка обязана быть готова");
    };
    let first = rig.readout_sums();
    rig.run(1, activation, output);
    assert!(matches!(rig.collect(1), SummaryCollect::Ready(_)));
    assert_eq!(
        rig.readout_sums(),
        first,
        "второй кадр слота удвоил суммы: накопители не обнулены"
    );
    assert_eq!(first, reference_sums(&map));
    assert_eq!(rig.buffers.uncollected_discarded(), 0, "оба кадра собраны вовремя");
    assert_no_validation_errors(&context);
}

#[test]
fn two_slots_do_not_mix() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    // Разные размеры выхода и сетки: суммы слотов обязаны различаться и каждая совпасть со своим эталоном.
    let small = (32, 16);
    let large = (120, 44);
    rig.run(
        0,
        SummaryActivation::Collect {
            grid: SummaryGrid::new(2, 2).unwrap(),
            shape: shape_for(small),
        },
        small,
    );
    rig.run(
        1,
        SummaryActivation::Collect {
            grid: SummaryGrid::new(3, 3).unwrap(),
            shape: shape_for(large),
        },
        large,
    );
    let SummaryCollect::Ready(map_large) = rig.collect(1) else {
        panic!("слот 1 обязан быть готов");
    };
    let sums_large = rig.readout_sums();
    let SummaryCollect::Ready(map_small) = rig.collect(0) else {
        panic!("слот 0 обязан быть готов");
    };
    let sums_small = rig.readout_sums();
    assert_eq!(sums_large, reference_sums(&map_large));
    assert_eq!(sums_small, reference_sums(&map_small));
    assert_ne!(sums_large.len(), sums_small.len());
    assert_no_validation_errors(&context);
}

#[test]
fn not_submitted_slot_has_nothing_pending_and_the_next_frame_starts_clean() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    let output = (48, 24);
    let activation = SummaryActivation::Collect {
        grid: SummaryGrid::square(4).unwrap(),
        shape: shape_for(output),
    };
    // Запись без сабмита: проверяем только учёт ожидания.
    let mut unsubmitted_begin = None;
    run_one_shot_blocking(&context, |command_buffer| {
        unsubmitted_begin = Some(
            rig.buffers
                .record_begin(command_buffer, 0, activation)
                .map_err(summary_error)?,
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(unsubmitted_begin, Some(SummaryBegin::Started));
    assert!(rig.buffers.is_pending(0).unwrap());
    assert_eq!(
        rig.buffers.note_not_submitted(0).unwrap(),
        SummaryDiscard::DiscardedPending
    );
    assert!(!rig.buffers.is_pending(0).unwrap());
    assert_eq!(
        rig.collect(0),
        SummaryCollect::NothingPending,
        "несобранный слот — не нулевая сводка"
    );
    assert_eq!(
        rig.buffers.note_not_submitted(0).unwrap(),
        SummaryDiscard::NothingPending
    );
    assert_eq!(rig.readout.zone_map(), None, "приёмник не тронут, чтения не было");
    // Следующий кадр слота после снятого ожидания не считается «вытеснением».
    assert_eq!(rig.run(0, activation, output), SummaryBegin::Started);
    let SummaryCollect::Ready(map) = rig.collect(0) else {
        panic!("кадр после снятого ожидания обязан собраться");
    };
    assert_eq!(rig.readout_sums(), reference_sums(&map));
    assert_no_validation_errors(&context);
}

#[test]
fn discarding_an_uncollected_summary_counts_a_loss_while_a_rollback_does_not() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    let output = (64, 32);
    let activation = SummaryActivation::Collect {
        grid: SummaryGrid::square(2).unwrap(),
        shape: shape_for(output),
    };
    // Пустой слот: нечего отбрасывать, счёт не растёт.
    assert_eq!(
        rig.buffers.discard_uncollected(0).unwrap(),
        SummaryDiscard::NothingPending
    );
    assert_eq!(rig.buffers.uncollected_discarded(), 0);
    // Записана и отправлена, но не собрана: потеря.
    rig.run(0, activation, output);
    assert_eq!(
        rig.buffers.discard_uncollected(0).unwrap(),
        SummaryDiscard::DiscardedPending
    );
    assert_eq!(rig.buffers.uncollected_discarded(), 1);
    assert_eq!(rig.collect(0), SummaryCollect::NothingPending);
    // Откат отправки потерей не считается.
    rig.run(0, activation, output);
    assert_eq!(
        rig.buffers.note_not_submitted(0).unwrap(),
        SummaryDiscard::DiscardedPending
    );
    assert_eq!(rig.buffers.uncollected_discarded(), 1);
    // Слот вне кольца — отдельная ошибка, счёт не меняется.
    assert!(matches!(
        rig.buffers.discard_uncollected(2),
        Err(SummaryError::SlotOutOfRange { slot: 2, slots: 2 })
    ));
    assert_eq!(rig.buffers.uncollected_discarded(), 1);
    assert_no_validation_errors(&context);
}

#[test]
fn absent_slot_is_a_distinct_error_for_every_operation() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut rig = SummaryRig::new(&context);
    let expect_out_of_range = |result: Result<(), SummaryError>| {
        assert!(
            matches!(result, Err(SummaryError::SlotOutOfRange { slot: 2, slots: 2 })),
            "{result:?}"
        );
    };
    expect_out_of_range(rig.buffers.binding(2).map(|_| ()));
    expect_out_of_range(rig.buffers.is_pending(2).map(|_| ()));
    expect_out_of_range(rig.buffers.note_not_submitted(2).map(|_| ()));
    let mut readout = SummaryReadout::new();
    expect_out_of_range(rig.buffers.collect(2, &mut readout).map(|_| ()));
    run_one_shot_blocking(&context, |command_buffer| {
        expect_out_of_range(rig.buffers.record_end(command_buffer, 2));
        expect_out_of_range(
            rig.buffers
                .record_begin(command_buffer, 2, SummaryActivation::DisabledInHeader)
                .map(|_| ()),
        );
        Ok(())
    })
    .unwrap();
    assert!(
        !rig.buffers.is_pending(0).unwrap(),
        "ошибка слота не трогает другие слоты"
    );
    assert!(ShaderSummaryBuffers::new(&context, 0, SummaryFields::new(&TEST_FIELD_NAMES).unwrap()).is_err());
}
