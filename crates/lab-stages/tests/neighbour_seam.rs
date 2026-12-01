//! Режим шва «чтение соседей» на настоящем GPU (RADV, полная validation): цепочка V4 продукта со стадиями стенда,
//! которые читают окрестность пикселя (сессия 04a плана `denoise`, находка I3-01 аудита 01).
//!
//! Итоги, которые проверяются:
//! * стадия получает три РАЗНЫХ буфера (вход, черновик, выход = мозаика Menon), вход за её проход не меняется и
//!   равен выходу уровней продукта, а выход равен CPU-эталону на кадре с резкими краями;
//! * две читающие соседей стадии подряд, три подряд и смесь с поэлементной стадией в одной цепочке дают
//!   последовательное применение эталонов — без копий и без лишних буферов;
//! * смена режима между кадрами (читающая → поэлементная → без стадии → снова читающая) не оставляет следов:
//!   каждый кадр равен своему эталону бит-в-бит;
//! * кадр не того размера или не того режима отвергается до команд, а следующий кадр снова как продукт.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::live_objects::LiveObjectKind;
use isp_model::cfa::BayerPattern;
use isp_vulkan::plane_meaning::PlaneMeaning;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, MosaicStageSlot, NeighbourPlanes,
    QualityError, StreamGeneration,
};
use lab_stages::stages::passthrough::STAGE as PASSTHROUGH;
use lab_stages::stages::teaching_echo::{HISTORY_WEIGHT, STAGE as ECHO};
use lab_stages::stages::teaching_neighbour_mean::{STAGE as MEAN, TeachingNeighbourMean};
use lab_stages::{
    LabStage, SettingsSet, StageActivity, StageChain, StageCreateError, StageDescriptor, StageFactory, StageGpuSetup,
    StageId, StageRegistry,
};
use support::capture::{CapturedPlanes, PlaneCapture, SeenPlanes, echoed, max_abs_difference, neighbour_mean};
use support::ledger::{Ledgered, StageWrite, take_ledger};
use support::{
    DetachedMeaning, HEIGHT, V4Bench, WIDTH, assert_no_validation_errors, extent, frame, gpu_context_or_skip,
    green_sites, probe_frame,
};

/// Допуск сверки с CPU: деление в шейдере (OpFDiv) — до 2,5 ULP, значения плоскости ≤ 1 (≈ 3·10⁻⁷ на шаг).
const MEAN_TOLERANCE: f32 = 2e-6;
/// Доля прошлого кадра учебного эха в смешанных цепочках.
const ECHO_WEIGHT: f32 = 0.5;

fn builtin_chain(bench: &V4Bench) -> StageChain {
    chain_with(bench, StageRegistry::builtin())
}

fn chain_with(bench: &V4Bench, registry: StageRegistry) -> StageChain {
    StageChain::new(
        &StageGpuSetup {
            context: &bench.context,
            extent: extent(),
            frame_slots: 1,
        },
        &registry,
    )
    .unwrap()
}

/// Набор реестра `registry`, в котором включены ровно `enabled`.
fn enabled_set(registry: &StageRegistry, enabled: &[StageId]) -> SettingsSet {
    let mut set = SettingsSet::defaults(registry);
    for stage in enabled {
        set.set_activity(*stage, StageActivity::Enabled).unwrap();
    }
    if enabled.contains(&ECHO.id) {
        set.set_knob(ECHO.id, HISTORY_WEIGHT.id, f64::from(ECHO_WEIGHT))
            .unwrap();
    }
    set
}

// --- Реестр с тремя копиями стадии «среднее соседей» (у каждой своё имя) и эхом между ними ---

const MEAN_A: StageDescriptor = StageDescriptor {
    id: StageId("mean_a"),
    ..MEAN
};
const MEAN_B: StageDescriptor = StageDescriptor {
    id: StageId("mean_b"),
    ..MEAN
};
const MEAN_C: StageDescriptor = StageDescriptor {
    id: StageId("mean_c"),
    ..MEAN
};

/// Стадия в обёртке журнала (см. `support::ledger`).
fn ledgered(stage: Result<Box<dyn LabStage>, StageCreateError>) -> Result<Box<dyn LabStage>, StageCreateError> {
    stage.map(|stage| Box::new(Ledgered(stage)) as Box<dyn LabStage>)
}

fn mean_stage(
    setup: &StageGpuSetup<'_>,
    descriptor: &'static StageDescriptor,
) -> Result<Box<dyn LabStage>, StageCreateError> {
    ledgered(TeachingNeighbourMean::new(setup, descriptor).map(|stage| Box::new(stage) as Box<dyn LabStage>))
}

fn create_mean_a(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    mean_stage(setup, &MEAN_A)
}
fn create_mean_b(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    mean_stage(setup, &MEAN_B)
}
fn create_mean_c(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    mean_stage(setup, &MEAN_C)
}
fn create_echo(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    ledgered((lab_stages::stages::teaching_echo::FACTORY.create)(setup))
}

static MIXED_REGISTRY: [StageFactory; 5] = [
    StageFactory {
        descriptor: &MEAN_A,
        create: create_mean_a,
    },
    StageFactory {
        descriptor: &MEAN_B,
        create: create_mean_b,
    },
    StageFactory {
        descriptor: &ECHO,
        create: create_echo,
    },
    StageFactory {
        descriptor: &MEAN_C,
        create: create_mean_c,
    },
    lab_stages::stages::passthrough::FACTORY,
];

/// Журнал кадра: стадии записали ровно по одной полнокадровой плоскости каждая, в порядке `enabled`; первая
/// читает вход шва, каждая следующая — то, что записала предыдущая (между ними нет лишнего шага), последняя
/// пишет мозаику Menon.
fn assert_ledger_is_a_copy_free_chain(
    ledger: &[StageWrite],
    enabled: &[StageId],
    planes: &CapturedPlanes,
    mosaic: DescriptorResource,
) {
    let SeenPlanes::ReadNeighbours { input, .. } = planes.seen else {
        panic!(
            "{enabled:?}: цепочка с читающей соседей стадией получила кадр {:?}",
            planes.seen
        );
    };
    let stages: Vec<StageId> = ledger.iter().map(|write| write.stage).collect();
    assert_eq!(stages, enabled, "записей стадий за кадр не столько, сколько стадий");
    let mut current = input;
    for write in ledger {
        assert_eq!(
            write.read, current,
            "{enabled:?}: `{}` читает не последнюю запись",
            write.stage
        );
        match write.access {
            MosaicStageAccess::InPlace => assert_eq!(write.written, write.read),
            MosaicStageAccess::ReadNeighbours => {
                assert_ne!(
                    write.written, write.read,
                    "{enabled:?}: `{}` читает соседей на месте",
                    write.stage
                );
            }
        }
        current = write.written;
    }
    assert_eq!(current, mosaic, "{enabled:?}: итог цепочки не в мозаике");
}

/// Кадр через цепочку `chain`, обёрнутую срезом; после кадра — срез и освобождённые слоты.
fn run_captured(
    bench: &mut V4Bench,
    capture: &mut PlaneCapture,
    chain: &mut StageChain,
    raw: &isp_vulkan::saturation::Raw10Frame,
    sequence: u64,
) -> (support::FrameRun, CapturedPlanes) {
    let context = bench.context.clone();
    let run = {
        let mut captured = capture.wrap(&context, chain);
        bench.run_with(
            raw,
            StreamGeneration(1),
            sequence,
            MosaicStageSlot::Stage(&mut captured),
        )
    };
    chain.release_slot_after_fence(0).unwrap();
    (run, capture.read())
}

fn assert_close(actual: &[f32], expected: &[f32], what: &str) {
    let error = max_abs_difference(actual, expected);
    assert!(error <= MEAN_TOLERANCE, "{what}: расхождение с эталоном {error}");
}

#[test]
fn neighbour_stage_reads_an_untouched_input_and_writes_the_reference_mean() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut chain = builtin_chain(&bench);
    let mut capture = PlaneCapture::new(&context);
    let registry = StageRegistry::builtin();
    let raw = probe_frame();

    // Самый первый кадр цепочки V4 — сразу «чтение соседей» (плоскости ещё ни разу не писались).
    chain.apply(&enabled_set(&registry, &[MEAN.id]));
    assert_eq!(chain.access(), MosaicStageAccess::ReadNeighbours);
    let buffers_before = context.live_objects().count(LiveObjectKind::Buffer);
    let (first_run, planes) = run_captured(&mut bench, &mut capture, &mut chain, &raw, 0);
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Buffer),
        buffers_before,
        "кадр «чтение соседей» создал буфер (копию плоскости)"
    );

    // Три разных буфера, выход — мозаика демозаика; вход — не мозаика (иначе стадия читала бы то, что пишет).
    let SeenPlanes::ReadNeighbours { input, scratch, output } = planes.seen else {
        panic!("стадия «чтение соседей» получила кадр {:?}", planes.seen);
    };
    assert_eq!(
        output,
        bench.workload.planes().mosaic().read_write_binding(),
        "выход — не мозаика Menon"
    );
    assert_ne!(input, output, "вход и выход — один буфер");
    assert!(
        scratch != input && scratch != output,
        "черновик совпал с входом или выходом"
    );
    // Вход за проход стадии не изменился.
    assert_eq!(
        planes.input_after, planes.input_before,
        "стадия или цепочка изменили вход"
    );

    // Вход — это выход уровней целиком: тот же кадр «на месте» (пустая стадия) видит в мозаике то же самое.
    let product = bench.run_product(&raw, 1);
    chain.apply(&enabled_set(&registry, &[PASSTHROUGH.id]));
    let (_, levels) = run_captured(&mut bench, &mut capture, &mut chain, &raw, 2);
    assert!(matches!(levels.seen, SeenPlanes::InPlace { .. }));
    assert_eq!(
        planes.input_before, levels.input_before,
        "вход стадии — не выход уровней"
    );
    assert_eq!(green_sites(&levels.input_before), green_sites(&product.green_plane));

    // Выход — эталон CPU по всему кадру; на пробнике со шахматкой фильтр заметно меняет мозаику.
    let expected = neighbour_mean(&planes.input_before, 1.0);
    assert_close(&planes.output_after, &expected, "среднее соседей");
    assert!(
        max_abs_difference(&expected, &planes.input_before) > 0.05,
        "пробник без краёв: фильтр ничего не изменил, тест ничего не доказывает"
    );
    // Menon прочёл именно выход стадии: на зелёных местах плоскость после кадра равна ему.
    assert_eq!(green_sites(&first_run.green_plane), green_sites(&planes.output_after));
    assert_ne!(first_run.output, product.output, "стадия должна менять картинку");

    // Тот же кадр после других кадров — та же картинка бит-в-бит: первый кадр не особый.
    chain.apply(&enabled_set(&registry, &[MEAN.id]));
    let (later_run, _) = run_captured(&mut bench, &mut capture, &mut chain, &raw, 3);
    assert_eq!(
        later_run.output, first_run.output,
        "первый кадр «чтения соседей» отличается от следующих"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn neighbour_stages_in_a_row_and_mixed_with_in_place_follow_the_sequential_reference() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let registry = StageRegistry::from_factories(&MIXED_REGISTRY);
    let mut capture = PlaneCapture::new(&context);
    let frames = [probe_frame(), frame(4)];
    let mean = |plane: &[f32]| neighbour_mean(plane, 1.0);

    // (стадии в порядке реестра, вход не должен меняться, эталон второго кадра по выходам уровней (первый, второй)).
    // Обе учебные стадии линейны и потому перестановочны: порядок стадий по значениям не виден, его проверяет журнал.
    type Reference = fn(&[f32], &[f32]) -> Vec<f32>;
    let cases: [(&[StageId], bool, Reference); 4] = [
        // Две читающие подряд: вход → черновик → мозаика.
        (&[MEAN_A.id, MEAN_B.id], true, |_, second| {
            neighbour_mean(&neighbour_mean(second, 1.0), 1.0)
        }),
        // Три читающие подряд: вход → мозаика → вход → мозаика (вход переиспользован цепочкой).
        (&[MEAN_A.id, MEAN_B.id, MEAN_C.id], false, |_, second| {
            neighbour_mean(&neighbour_mean(&neighbour_mean(second, 1.0), 1.0), 1.0)
        }),
        // Эхо между читающими: правит черновик на месте; память — вход эха прошлого кадра.
        (&[MEAN_A.id, ECHO.id, MEAN_C.id], true, |first, second| {
            let memory = neighbour_mean(first, 1.0);
            neighbour_mean(&echoed(&neighbour_mean(second, 1.0), &memory, ECHO_WEIGHT), 1.0)
        }),
        // Эхо до первой читающей: правит вход на месте.
        (&[ECHO.id, MEAN_C.id], false, |first, second| {
            neighbour_mean(&echoed(second, first, ECHO_WEIGHT), 1.0)
        }),
    ];
    for (enabled, input_kept, second_reference) in cases {
        // Новая цепочка: память эха пуста, первый кадр её начинает (эхо на нём — тождество).
        let mut chain = chain_with(&bench, registry);
        chain.apply(&enabled_set(&registry, enabled));
        assert_eq!(chain.access(), MosaicStageAccess::ReadNeighbours, "{enabled:?}");
        let mosaic = bench.workload.planes().mosaic().read_write_binding();
        take_ledger();
        let (_, first) = run_captured(&mut bench, &mut capture, &mut chain, &frames[0], 0);
        assert_ledger_is_a_copy_free_chain(&take_ledger(), enabled, &first, mosaic);
        let (second_run, second) = run_captured(&mut bench, &mut capture, &mut chain, &frames[1], 1);
        assert_ledger_is_a_copy_free_chain(&take_ledger(), enabled, &second, mosaic);

        let readers = enabled.iter().filter(|id| **id != ECHO.id).count();
        let first_reference = (0..readers).fold(first.input_before.clone(), |plane, _| mean(&plane));
        assert_close(&first.output_after, &first_reference, &format!("{enabled:?}, кадр 1"));
        let expected = second_reference(&first.input_before, &second.input_before);
        assert_close(&second.output_after, &expected, &format!("{enabled:?}, кадр 2"));
        assert_eq!(green_sites(&second_run.green_plane), green_sites(&second.output_after));
        if input_kept {
            assert_eq!(second.input_after, second.input_before, "{enabled:?}: вход переписан");
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn switching_modes_between_frames_keeps_every_frame_exact() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut chain = builtin_chain(&bench);
    let registry = StageRegistry::builtin();
    let raw = probe_frame();
    let product = bench.run_product(&raw, 0);
    let run_set = |bench: &mut V4Bench, chain: &mut StageChain, enabled: &[StageId], sequence| {
        chain.apply(&enabled_set(&registry, enabled));
        let run = bench.run_with(&raw, StreamGeneration(1), sequence, chain.slot());
        chain.release_slot_after_fence(0).unwrap();
        run
    };

    // Первый кадр цепочки — сразу «чтение соседей».
    let neighbours = run_set(&mut bench, &mut chain, &[MEAN.id], 0);
    assert_ne!(neighbours.output, product.output);
    // Обратно на месте: уровни снова пишут в мозаику (иначе Menon прочёл бы мозаику прошлого кадра).
    let in_place = run_set(&mut bench, &mut chain, &[PASSTHROUGH.id], 1);
    assert_eq!(
        in_place.output, product.output,
        "после «чтения соседей» поэлементный кадр ушёл от продукта"
    );
    assert_eq!(in_place.green_plane, product.green_plane);
    let empty = run_set(&mut bench, &mut chain, &[], 2);
    assert_eq!(
        empty.output, product.output,
        "пустой слот после «чтения соседей» ушёл от продукта"
    );
    // Снова «чтение соседей», теперь вместе с пустой поэлементной: картинка та же, что у первого такого кадра.
    let again = run_set(&mut bench, &mut chain, &[PASSTHROUGH.id, MEAN.id], 3);
    assert_eq!(
        again.output, neighbours.output,
        "второй кадр «чтения соседей» не повторил первый"
    );
    assert_eq!(again.green_plane, neighbours.green_plane);
    assert_no_validation_errors(&context);
}

#[test]
fn an_in_place_stage_keeps_its_memory_across_mode_switches_and_follows_the_reference() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut chain = builtin_chain(&bench);
    let mut capture = PlaneCapture::new(&context);
    let registry = StageRegistry::builtin();
    let frames = [probe_frame(), frame(4), frame(5)];

    // Эхо включено все три кадра (память не сбрасывается), а режим цепочки меняется: на месте → «чтение соседей»
    // (эхо правит вход) → снова на месте (эхо правит мозаику). Набор дескрипторов эха переезжает между буферами.
    chain.apply(&enabled_set(&registry, &[ECHO.id]));
    let (_, first) = run_captured(&mut bench, &mut capture, &mut chain, &frames[0], 0);
    assert!(matches!(first.seen, SeenPlanes::InPlace { .. }));
    assert_eq!(first.output_after, first.input_before, "первый кадр эха — тождество");

    chain.apply(&enabled_set(&registry, &[ECHO.id, MEAN.id]));
    let (_, second) = run_captured(&mut bench, &mut capture, &mut chain, &frames[1], 1);
    assert!(matches!(second.seen, SeenPlanes::ReadNeighbours { .. }));
    let echoed_second = echoed(&second.input_before, &first.input_before, ECHO_WEIGHT);
    assert_close(
        &second.output_after,
        &neighbour_mean(&echoed_second, 1.0),
        "эхо → среднее",
    );

    chain.apply(&enabled_set(&registry, &[ECHO.id]));
    let (third_run, third) = run_captured(&mut bench, &mut capture, &mut chain, &frames[2], 2);
    assert!(matches!(third.seen, SeenPlanes::InPlace { .. }));
    // Память эха — его выход прошлого кадра (до среднего), а не мозаика после среднего.
    let expected = echoed(&third.input_before, &echoed_second, ECHO_WEIGHT);
    assert_close(&third.output_after, &expected, "эхо после смены режима");
    assert_eq!(green_sites(&third_run.green_plane), green_sites(&third.output_after));
    assert_no_validation_errors(&context);
}

/// Стадия, которая объявляет «на месте», а внутри — цепочка с читающей соседей стадией (дефект режима).
struct MisdeclaredAccess<'a>(&'a mut StageChain);

impl MosaicStage for MisdeclaredAccess<'_> {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::InPlace
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.0.check(frame)
    }

    fn record(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
    ) -> Result<(), QualityError> {
        self.0.record(command_buffer, frame)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.0.release_slot_after_fence(frame_slot)
    }
}

#[test]
fn wrong_size_or_wrong_mode_is_rejected_before_commands_and_the_next_frame_is_the_product() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let registry = StageRegistry::builtin();
    let raw = probe_frame();
    let product = bench.run_product(&raw, 0);

    // Стадия создана под другой размер (смена размера кадра без пересоздания стадий).
    let mut small = StageChain::new(
        &StageGpuSetup {
            context: &context,
            extent: ash::vk::Extent2D { width: 32, height: 24 },
            frame_slots: 1,
        },
        &registry,
    )
    .unwrap();
    small.apply(&enabled_set(&registry, &[MEAN.id]));
    let error = bench
        .try_run_with(&raw, StreamGeneration(1), 1, small.slot())
        .err()
        .expect("стадия не того размера должна отказать");
    assert!(error.contains("создана под"), "{error}");

    // Режим объявлен «на месте», а цепочке нужно «чтение соседей»: отказ, а не гонка на месте.
    let mut chain = builtin_chain(&bench);
    chain.apply(&enabled_set(&registry, &[MEAN.id]));
    let mut misdeclared = MisdeclaredAccess(&mut chain);
    let error = bench
        .try_run_with(&raw, StreamGeneration(1), 2, MosaicStageSlot::Stage(&mut misdeclared))
        .err()
        .expect("кадр не того режима должен отказать");
    assert!(error.contains("режим"), "{error}");

    // Отказы — до команд: цепочка V4 не застряла, следующий кадр как в продукте.
    let after = bench.run_product(&raw, 3);
    assert_eq!(after.output, product.output);
    assert_no_validation_errors(&context);
}

/// Кадр «чтение соседей» с плоскостями `planes` и смыслом `meaning` (остальное — как у стенда).
fn neighbour_frame<'a>(planes: NeighbourPlanes<'a>, meaning: &'a PlaneMeaning) -> MosaicStageFrame<'a> {
    MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(planes),
        extent: extent(),
        pattern: BayerPattern::BGGR,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 0,
        meaning,
    }
}

#[test]
fn a_neighbour_frame_with_coinciding_buffers_is_refused_by_the_stage_and_the_chain_before_commands() {
    let Some(context) = gpu_context_or_skip() else { return };
    let setup = StageGpuSetup {
        context: &context,
        extent: extent(),
        frame_slots: 1,
    };
    let registry = StageRegistry::builtin();
    let mut stage = TeachingNeighbourMean::new(&setup, &MEAN).unwrap();
    let mut chain = StageChain::new(&setup, &registry).unwrap();
    chain.apply(&enabled_set(&registry, &[MEAN.id]));
    let plane = || DeviceBuffer::new(&context, u64::from(WIDTH) * u64::from(HEIGHT) * 4).unwrap();
    let (first, second, third) = (plane(), plane(), plane());
    let detached = DetachedMeaning::new(&context);

    // Контроль: три разных буфера стадия принимает — отказ ниже вызван именно совпадением.
    let distinct = neighbour_frame(
        NeighbourPlanes {
            input: &first,
            scratch: &second,
            output: &third,
        },
        &detached.meaning,
    );
    stage.check(&distinct).expect("три разных буфера — кадр годится");
    chain
        .check(&distinct)
        .expect("три разных буфера — кадр годится и цепочке");

    let coinciding = [
        (
            "вход и выход",
            NeighbourPlanes {
                input: &first,
                scratch: &second,
                output: &first,
            },
        ),
        (
            "вход и черновик",
            NeighbourPlanes {
                input: &first,
                scratch: &first,
                output: &third,
            },
        ),
        (
            "черновик и выход",
            NeighbourPlanes {
                input: &first,
                scratch: &third,
                output: &third,
            },
        ),
    ];
    for (pair, planes) in coinciding {
        let frame = neighbour_frame(planes, &detached.meaning);
        let refused = |who: &str, outcome: Result<(), QualityError>| {
            assert!(
                matches!(&outcome, Err(QualityError::InvalidInput { what }) if what.contains(pair)),
                "{pair}, {who}: {outcome:?}"
            );
        };
        // Сначала проверки (они без команд), и только после их отказа — запись: буфер команд пустой (null),
        // поэтому отказ записи обязан случиться до первой команды, иначе запись в него упала бы.
        refused("check стадии", stage.check(&frame));
        refused("check цепочки", chain.check(&frame));
        let null_commands = ash::vk::CommandBuffer::null();
        refused("record стадии", stage.record(null_commands, &frame));
        refused("record цепочки", chain.record(null_commands, &frame));
    }
    assert_no_validation_errors(&context);
}
