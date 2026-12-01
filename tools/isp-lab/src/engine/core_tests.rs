//! Тесты ядра стенда без окна: серия с диска → ISP продукта и стадии → картинка, на настоящем GPU (полная
//! validation). Окно, мышь и клавиши проверяет владелец руками.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use std::time::{Duration, Instant};

use gpu_vulkan::frame_sink::{FrameSink, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::one_shot_queue::OneShotSubmitter;
use gpu_vulkan::saturation::HostRawFrame;
use isp_model::color::dng::CameraNeutral;
use isp_vulkan::quality::{StreamGeneration, VideoFrameInput, VideoHeadroomConfig, VideoHeadroomWorkload};
use isp_vulkan::viewfinder::{
    IspStageSet, OutputAllocation, ViewfinderFrame, ViewfinderGeometry, ViewfinderIsp, ViewfinderIspConfig,
};
use lab_stages::stages::passthrough::STAGE as PASSTHROUGH;
use lab_stages::stages::teaching_echo::{HISTORY_WEIGHT, STAGE as ECHO};
use lab_stages::{SettingsSet, StageActivity, StageRegistry};

use super::api::{Comparison, EngineCommand, GapNote, IspPath, NeutralSource, SideSource};
use super::frame_job::{ComposePlan, GpuKit, OpenSeries, run_frame};
use crate::config::{LabConfig, ValidationChoice};
use crate::gpu::compose::Composer;
use crate::gpu::context::create_context;
use crate::playback::{Playback, PlaybackCommand};
use crate::test_series::{HEIGHT, PHONE_GAINS, TestDir, WIDTH, raw_of, write_series};
use crate::view::{ComparisonLayout, PixelExtent, Side, ViewTransform};

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

pub(super) fn config(root: &std::path::Path) -> LabConfig {
    LabConfig {
        series_root: root.to_owned(),
        settings_dir: root.join("sets"),
        pause_warmup_frames: 2,
        validation: ValidationChoice::Full,
        gpu_wait: Duration::from_secs(10),
        motion_profile: crate::config::default_motion_profile_path(),
        noise_table: crate::config::default_noise_table_path(),
        snapshot: None,
        snapshot_size: crate::config::DEFAULT_SNAPSHOT_SIZE,
        snapshot_zoom: None,
        snapshot_center: None,
        open_series: None,
        start: crate::config::StartPreset::default(),
    }
}

/// Объекты GPU движка с полной validation; нет GPU — паника, если пропуск не попросили явно.
pub(super) fn kit_or_skip(root: &std::path::Path) -> Option<GpuKit> {
    let context = match create_context(&config(root)) {
        Ok(context) => context,
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error}");
            return None;
        }
        Err(error) => panic!("GPU недоступен: {error}. {SKIP_ENV}=1 — пропустить осознанно"),
    };
    Some(GpuKit {
        submitter: OneShotSubmitter::new(&context, 2).unwrap(),
        composer: Composer::new(&context).unwrap(),
        scopes: crate::gpu::stand_scopes::StandScopes::new(&context).unwrap(),
        registry: StageRegistry::builtin(),
        wait: Duration::from_secs(10),
        context,
    })
}

pub(super) fn assert_no_validation_errors(kit: &GpuKit) {
    kit.context.wait_idle().unwrap();
    let report = kit.context.validation_report();
    assert_eq!(report.errors, 0, "validation: {report:?}");
}

pub(super) fn open(dir: &TestDir, settings: [SettingsSet; 2]) -> OpenSeries {
    let series_dir = write_series(dir.path(), "20261129-120000_cam2");
    OpenSeries::open(&series_dir, settings, StreamGeneration(1)).unwrap().0
}

pub(super) fn defaults() -> SettingsSet {
    SettingsSet::defaults(&StageRegistry::builtin())
}

pub(super) fn enabled(stage: lab_stages::StageId) -> SettingsSet {
    let mut set = defaults();
    set.set_activity(stage, StageActivity::Enabled).unwrap();
    set
}

pub(super) fn echo(weight: f64) -> SettingsSet {
    let mut set = enabled(ECHO.id);
    set.set_knob(ECHO.id, HISTORY_WEIGHT.id, weight).unwrap();
    set
}

/// Картинка стороны качественного пути после кадра (полная точность).
pub(super) fn side_pixels(series: &OpenSeries, source: SideSource) -> Vec<[f32; 4]> {
    let (image, last_use) = series.sides.existing_quality(source).unwrap().picture().unwrap();
    read_storage_image_rgba(image, last_use).unwrap()
}

/// Нейтраль, которую назвал «телефон» в тестовой серии (усиления → 1/g).
fn phone_neutral() -> CameraNeutral {
    let [red, green_even, green_odd, blue] = PHONE_GAINS.map(f64::from);
    CameraNeutral::new([1.0 / red, 2.0 / (green_even + green_odd), 1.0 / blue]).unwrap()
}

/// Независимый путь: продуктовая цепочка V4 напрямую, кадр из генератора, а не из файла серии.
fn product_v4(kit: &GpuKit, series: &OpenSeries, sequence: u64) -> Vec<[f32; 4]> {
    let raw = raw_of(sequence);
    let host = HostRawFrame::new(&kit.context, raw.width, raw.height, raw.row_stride_bytes, &raw.bytes).unwrap();
    let source = host.source();
    let params = series.isp.quality_params(phone_neutral()).unwrap();
    let mut config = VideoHeadroomConfig {
        frame_slots: 1,
        ..VideoHeadroomConfig::default()
    };
    config.temporal_denoise.enabled = false;
    let extent = ash::vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let mut workload = VideoHeadroomWorkload::new(&kit.context, extent, &config).unwrap();
    let mut sink = OffscreenFrameSink::new(
        &kit.context,
        &OffscreenFrameSinkDesc {
            extent,
            format_policy: config.output_format.storage_policy(),
            frame_slots: 1,
            reader: ConsumerStage::Compute,
        },
    )
    .unwrap();
    let input = VideoFrameInput {
        source: &source,
        params: &params,
        valid_area: series.isp.layout().valid_area,
        stream: StreamGeneration(1),
        sequence,
        presentation_time_ns: 0,
    };
    run_one_shot_blocking(&kit.context, |command_buffer| {
        source.record_acquire_for(&kit.context, command_buffer, ConsumerStage::Compute);
        workload.record(command_buffer, 0, &input, &mut sink).map_err(|error| {
            gpu_vulkan::error::GpuError::InvalidState {
                what: error.to_string(),
            }
        })?;
        source.record_release_for(&kit.context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    sink.after_submit(0).unwrap();
    read_storage_image_rgba(sink.image(0).unwrap(), sink.last_use(0).unwrap()).unwrap()
}

pub(super) fn plan(comparison: Comparison, generation: u64) -> ComposePlan {
    let frame = PixelExtent {
        width: WIDTH,
        height: HEIGHT,
    };
    ComposePlan {
        path: IspPath::Quality,
        comparison,
        view: ViewTransform {
            zoom: crate::view::Zoom::percent(100),
            center: [f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0],
            rotation: crate::view::Rotation::None,
        },
        viewport: frame,
        probe: Some([10, 20]),
        generation,
        removed_gain: crate::removed_gain::RemovedGain::default(),
        scopes: super::api::ScopesTarget::Off,
    }
}

const QUALITY_BOTH: [SideSource; 2] = [SideSource::Product, SideSource::SetA];

#[test]
fn series_through_the_product_side_and_an_empty_stage_equals_product_v4_bit_for_bit() {
    let dir = TestDir::new("parity");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [enabled(PASSTHROUGH.id), defaults()]);
    run_frame(&mut kit, &mut series, 0, true, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    let product = product_v4(&kit, &series, 0);
    assert_eq!(
        side_pixels(&series, SideSource::Product),
        product,
        "сторона «продукт» ушла от V4 продукта"
    );
    assert_eq!(
        side_pixels(&series, SideSource::SetA),
        product,
        "пустая стадия изменила картинку"
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn viewfinder_side_equals_the_product_fused_pass_bit_for_bit() {
    let dir = TestDir::new("viewfinder");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [defaults(), defaults()]);
    // Сторона «продукт» на пути видоискателя — слитый проход.
    run_frame(
        &mut kit,
        &mut series,
        0,
        true,
        None,
        &[SideSource::Product],
        IspPath::Viewfinder,
    )
    .unwrap();
    let image = series.sides.existing_viewfinder().unwrap().image().unwrap();
    let lab = read_storage_image_rgba(image.storage_image(), image.current_use()).unwrap();

    let raw = raw_of(0);
    let host = HostRawFrame::new(&kit.context, raw.width, raw.height, raw.row_stride_bytes, &raw.bytes).unwrap();
    let source = host.source();
    let params = series.isp.viewfinder_params(phone_neutral()).unwrap();
    let mut isp = ViewfinderIsp::new(
        &kit.context,
        &ViewfinderIspConfig {
            frame_slots: 1,
            ..ViewfinderIspConfig::default()
        },
    )
    .unwrap();
    let rect = camera_contract::geometry::PixelRect {
        left: 0,
        top: 0,
        size: camera_contract::geometry::PixelSize::new(WIDTH, HEIGHT),
    };
    run_one_shot_blocking(&kit.context, |command_buffer| {
        source.record_acquire_for(&kit.context, command_buffer, ConsumerStage::Compute);
        isp.record(
            command_buffer,
            &ViewfinderFrame {
                source: &source,
                params: &params,
                geometry: ViewfinderGeometry {
                    valid_area: rect,
                    crop: rect,
                    sensor_orientation: camera_contract::geometry::SensorOrientation::Degrees0,
                    allocation: OutputAllocation::Exact,
                },
                display_color_space: gpu_vulkan::swapchain::config::DisplayColorSpace::Srgb,
                stages: IspStageSet::ALL,
                frame: gpu_vulkan::backdrop::BackdropFrameNumber(1),
                frame_slot: 0,
                reader: ConsumerStage::Compute,
            },
        )
        .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
            what: error.to_string(),
        })?;
        source.record_release_for(&kit.context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let direct = isp.image().unwrap();
    let product = read_storage_image_rgba(direct.storage_image(), direct.current_use()).unwrap();
    assert_eq!(lab, product, "видоискатель стенда ушёл от слитого прохода продукта");
    assert_no_validation_errors(&kit);
}

#[test]
fn teaching_knob_changes_the_picture_and_a_saved_set_reproduces_it_exactly() {
    let dir = TestDir::new("knob");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    // Набор с учебной стадией проходит круг «JSON → набор» до того, как попасть в движок.
    let text = echo(0.5).to_json().unwrap();
    let loaded = SettingsSet::from_json(&text, &StageRegistry::builtin()).unwrap();
    let mut series = open(&dir, [loaded, defaults()]);
    run_frame(&mut kit, &mut series, 0, true, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    // Первый кадр памяти проходит нетронутым.
    assert_eq!(
        side_pixels(&series, SideSource::SetA),
        side_pixels(&series, SideSource::Product)
    );
    run_frame(&mut kit, &mut series, 1, false, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    let with_echo = side_pixels(&series, SideSource::SetA);
    assert_ne!(
        with_echo,
        side_pixels(&series, SideSource::Product),
        "ручка должна менять картинку"
    );

    // Та же серия с набором, собранным руками (не из файла), даёт те же пиксели.
    let mut again = open(&TestDir::new("knob-again"), [echo(0.5), defaults()]);
    run_frame(&mut kit, &mut again, 0, true, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    run_frame(&mut kit, &mut again, 1, false, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    assert_eq!(side_pixels(&again, SideSource::SetA), with_echo);

    // Набор по умолчанию (стадии выключены) возвращает картинку продукта.
    again.sides.set_settings(super::api::SettingsSlot::A, defaults());
    run_frame(&mut kit, &mut again, 2, false, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    assert_eq!(
        side_pixels(&again, SideSource::SetA),
        side_pixels(&again, SideSource::Product)
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn seek_resets_stage_memory_so_the_first_frame_after_it_equals_the_first_frame_of_the_series() {
    let dir = TestDir::new("seek");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.75), defaults()]);
    let mut playback = Playback::new(series.source.frame_count(), 2);
    let mut first_pass = None;
    // Играем кадры 0, 1, 2 по автомату проигрывания, затем перематываем на 0.
    playback.command(PlaybackCommand::Play);
    for _ in 0..3 {
        let work = playback.next_work();
        let crate::playback::FrameWork::Process { index, memory } = work else {
            panic!("при игре ожидался кадр, а не {work:?}");
        };
        let reset = memory == crate::playback::MemoryContinuity::ResetBefore;
        run_frame(
            &mut kit,
            &mut series,
            index,
            reset,
            None,
            &QUALITY_BOTH,
            IspPath::Quality,
        )
        .unwrap();
        if index == 0 {
            first_pass = Some(side_pixels(&series, SideSource::SetA));
        }
        playback.done(work);
    }
    playback.command(PlaybackCommand::Seek(0));
    let work = playback.next_work();
    let crate::playback::FrameWork::Process { index: 0, memory } = work else {
        panic!("перемотка при игре: ожидался кадр 0, а не {work:?}");
    };
    assert_eq!(memory, crate::playback::MemoryContinuity::ResetBefore);
    run_frame(&mut kit, &mut series, 0, true, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    assert_eq!(
        Some(side_pixels(&series, SideSource::SetA)),
        first_pass,
        "после перемотки подмешана старая память"
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn shutter_picture_is_before_on_the_left_and_after_on_the_right() {
    let dir = TestDir::new("shutter");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.75), defaults()]);
    run_frame(&mut kit, &mut series, 0, true, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    let single = |side| Comparison {
        layout: ComparisonLayout::Single(side),
        ..Comparison::before_after()
    };
    // Кадр 1 с эхом: «до» и «после» различаются. Картинки одной стороны собираются из тех же сторон заново.
    let shutter = Comparison {
        layout: ComparisonLayout::Shutter { split: 0.25 },
        ..Comparison::before_after()
    };
    let outcome = run_frame(
        &mut kit,
        &mut series,
        1,
        false,
        Some(plan(shutter, 1)),
        &QUALITY_BOTH,
        IspPath::Quality,
    )
    .unwrap();
    let composed = outcome.composed.unwrap();
    let before = super::frame_job::run_compose_only(&mut kit, &mut series, plan(single(Side::Left), 2)).unwrap();
    let after = super::frame_job::run_compose_only(&mut kit, &mut series, plan(single(Side::Right), 3)).unwrap();
    assert_ne!(before.picture.rgba8, after.picture.rgba8);
    let boundary = (0.25 * f64::from(WIDTH)).round() as usize;
    let row_bytes = WIDTH as usize * 4;
    for row in 0..HEIGHT as usize {
        let range = |from: usize, to: usize| row * row_bytes + from * 4..row * row_bytes + to * 4;
        assert_eq!(
            composed.picture.rgba8[range(0, boundary)],
            before.picture.rgba8[range(0, boundary)],
            "строка {row}"
        );
        assert_eq!(
            composed.picture.rgba8[range(boundary, WIDTH as usize)],
            after.picture.rgba8[range(boundary, WIDTH as usize)],
            "строка {row}"
        );
    }
    // Значение под курсором — полная точность обеих сторон в одном пикселе кадра.
    let probe = composed.probe.unwrap();
    assert_eq!(probe.frame_pixel, [10, 20]);
    let product = side_pixels(&series, SideSource::Product)[(20 * WIDTH + 10) as usize];
    assert_eq!(probe.left_rgb, [product[0], product[1], product[2]]);
    let report = super::frame_job::probe_report(&series, IspPath::Quality, &composed).unwrap();
    assert!(matches!(report.raw, Some((_, 'R' | 'G' | 'B'))), "{report:?}");
    assert_no_validation_errors(&kit);
}

#[test]
fn a_series_with_a_named_skip_plays_and_shows_the_gap_and_the_white_source() {
    let dir = TestDir::new("skips");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [defaults(), defaults()]);
    assert_eq!(series.source.frame_count(), 4);
    let comparison = Comparison::before_after();
    for index in 0..4 {
        run_frame(
            &mut kit,
            &mut series,
            index,
            index == 0,
            Some(plan(comparison, index + 1)),
            &QUALITY_BOTH,
            IspPath::Quality,
        )
        .unwrap();
        let report = &series.shown.as_ref().unwrap().report;
        assert_eq!(report.index, index);
        match index {
            // Кадр 2 записан после пропуска кадра камеры 2 (переполнение очереди).
            2 => assert_eq!(
                report.gap_before,
                Some(GapNote {
                    missing_frames: 1,
                    reasons: vec!["QueueOverflow".to_owned()],
                })
            ),
            _ => assert_eq!(report.gap_before, None, "кадр {index}"),
        }
        // У кадра камеры 3 (индекс 2) нет метаданных: белое прошлого кадра с подсказкой.
        let expected_white = if index == 2 {
            NeutralSource::PhonePreviousFrame { from_index: 1 }
        } else {
            NeutralSource::PhoneThisFrame
        };
        assert_eq!(report.neutral, expected_white, "кадр {index}");
    }
    assert_no_validation_errors(&kit);
}

#[test]
fn the_engine_thread_opens_a_series_shows_frames_and_plays_to_the_end() {
    let dir = TestDir::new("engine");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let series_dir = write_series(dir.path(), "20261129-130000_cam2");
    let engine = super::EngineHandle::spawn(config(dir.path()), Box::new(|| {})).unwrap();
    engine.send(EngineCommand::SetViewport(PixelExtent {
        width: 320,
        height: 240,
    }));
    engine.send(EngineCommand::OpenSeries(series_dir));
    let shown = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 0)
    });
    assert!(shown.picture.is_some(), "первый кадр должен дойти до картинки окна");
    assert_eq!(
        shown.picture.as_ref().unwrap().extent,
        PixelExtent {
            width: 320,
            height: 240
        }
    );
    assert_eq!(shown.series.as_ref().unwrap().frames_skipped, 1);
    engine.send(EngineCommand::Playback(PlaybackCommand::SetLoop(
        crate::playback::LoopMode::StopAtEnd,
    )));
    engine.send(EngineCommand::Playback(PlaybackCommand::Play));
    let ended = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 3)
    });
    assert_eq!(ended.error, None);
    let generation = ended.picture.as_ref().unwrap().generation;
    assert!(generation >= 4, "каждый кадр — новая картинка, а не {generation}");
    // Шаг назад на паузе пересчитывает кадр 2 (с разбегом) и показывает его.
    engine.send(EngineCommand::Playback(PlaybackCommand::StepBackward));
    let back = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 2)
    });
    assert_eq!(back.error, None);
}

fn wait_until(
    engine: &super::EngineHandle,
    mut condition: impl FnMut(&super::api::EngineSnapshot) -> bool,
) -> super::api::EngineSnapshot {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = engine.snapshot();
        if condition(&snapshot) {
            return snapshot;
        }
        assert!(snapshot.error.is_none(), "движок сообщил ошибку: {:?}", snapshot.error);
        assert!(Instant::now() < deadline, "не дождались состояния: {snapshot:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---- Сбои и восстановление (найдено ревью сессии 02) ----

mod failing_stage {
    //! Стадия, чья запись всегда отказывает: проверка, что сбой кадра не «залипает» движок.
    use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
    use lab_stages::{
        LabStage, MemoryReset, StageCreateError, StageDescriptor, StageFactory, StageGpuSetup, StageId, StageKnobs,
        StageMemoryState,
    };

    pub const STAGE: StageDescriptor = StageDescriptor {
        id: StageId("always_fails"),
        title: "Отказывает всегда",
        hint: "",
        knobs: &[],
        inputs: &[],
        access: MosaicStageAccess::InPlace,
    };

    pub static REGISTRY: [StageFactory; 2] = [
        lab_stages::stages::passthrough::FACTORY,
        StageFactory {
            descriptor: &STAGE,
            create,
        },
    ];

    struct AlwaysFails;

    fn create(_setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
        Ok(Box::new(AlwaysFails))
    }

    impl MosaicStage for AlwaysFails {
        fn access(&self) -> MosaicStageAccess {
            STAGE.access
        }

        fn check(&self, _frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
            Ok(())
        }

        fn record(
            &mut self,
            _command_buffer: ash::vk::CommandBuffer,
            _frame: &MosaicStageFrame<'_>,
        ) -> Result<(), QualityError> {
            Err(QualityError::InvalidInput {
                what: "тестовая стадия отказывает".to_owned(),
            })
        }

        fn release_slot_after_fence(&mut self, _frame_slot: usize) -> Result<(), QualityError> {
            Ok(())
        }
    }

    impl LabStage for AlwaysFails {
        fn descriptor(&self) -> &'static StageDescriptor {
            &STAGE
        }

        fn apply_knobs(&mut self, _knobs: &StageKnobs) {}

        fn reset_memory(&mut self, _reason: MemoryReset) {}

        fn memory_state(&self) -> StageMemoryState {
            StageMemoryState::Stateless
        }
    }
}

#[test]
fn a_stage_failure_mid_frame_does_not_wedge_the_engine() {
    let dir = TestDir::new("failure");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let registry = StageRegistry::from_factories(&failing_stage::REGISTRY);
    let series_dir = write_series(dir.path(), "20261129-160000_cam2");
    let engine = super::EngineHandle::spawn_with_registry(config(dir.path()), registry, Box::new(|| {})).unwrap();
    let mut failing = SettingsSet::defaults(&registry);
    failing
        .set_activity(failing_stage::STAGE.id, StageActivity::Enabled)
        .unwrap();
    engine.send(EngineCommand::SetSettings {
        slot: super::api::SettingsSlot::A,
        settings: failing,
    });
    engine.send(EngineCommand::SetViewport(PixelExtent {
        width: 160,
        height: 120,
    }));
    engine.send(EngineCommand::OpenSeries(series_dir));
    // Сторона «продукт» записала кадр, сторона A — упала посреди того же командного буфера.
    let failed = wait_for_snapshot(&engine, |snapshot| snapshot.error.is_some());
    assert!(
        failed
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("тестовая стадия отказывает"),
        "{:?}",
        failed.error
    );
    // Стадию выключили — тот же кадр пересчитывается и доходит до картинки, без «слот уже привязан».
    engine.send(EngineCommand::SetSettings {
        slot: super::api::SettingsSlot::A,
        settings: SettingsSet::defaults(&registry),
    });
    let recovered = wait_for_snapshot(&engine, |snapshot| {
        snapshot.error.is_none() && snapshot.frame.as_ref().is_some_and(|frame| frame.index == 0)
    });
    assert!(recovered.picture.is_some());
    engine.send(EngineCommand::Playback(PlaybackCommand::StepForward));
    let next = wait_for_snapshot(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 1)
    });
    assert_eq!(next.error, None);
}

#[test]
fn a_series_that_does_not_open_is_reported_to_the_window() {
    let dir = TestDir::new("bad-open");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let engine = super::EngineHandle::spawn(config(dir.path()), Box::new(|| {})).unwrap();
    engine.send(EngineCommand::OpenSeries(dir.path().join("no-such-series")));
    let reported = wait_for_snapshot(&engine, |snapshot| snapshot.error.is_some());
    assert!(reported.series.is_none());
    assert!(reported.picture.is_none());
    assert!(
        reported.error.as_deref().unwrap_or_default().contains("no-such-series"),
        "{:?}",
        reported.error
    );
}

#[test]
fn white_of_a_frame_never_comes_from_a_later_frame_after_seeking_back() {
    let dir = TestDir::new("white-seek");
    let mut series = open(&dir, [defaults(), defaults()]);
    // Индекс 3 (кадр камеры 4) — с подсказкой; индекс 2 (кадр камеры 3) — без метаданных.
    let later = series.source.frame(3).unwrap().passport;
    let without_hints = series.source.frame(2).unwrap().passport;
    assert_eq!(series.neutral.neutral_for(3, &later).1, NeutralSource::PhoneThisFrame);
    assert_eq!(
        series.neutral.neutral_for(2, &without_hints).1,
        NeutralSource::ProfileFallback,
        "белое кадра 2 не может прийти с кадра 3"
    );
    let earlier = series.source.frame(1).unwrap().passport;
    series.neutral.neutral_for(1, &earlier);
    assert_eq!(
        series.neutral.neutral_for(2, &without_hints).1,
        NeutralSource::PhonePreviousFrame { from_index: 1 }
    );
}

/// Ждёт состояния движка, не роняя тест на промежуточной ошибке (в отличие от [`wait_until`]).
fn wait_for_snapshot(
    engine: &super::EngineHandle,
    mut condition: impl FnMut(&super::api::EngineSnapshot) -> bool,
) -> super::api::EngineSnapshot {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = engine.snapshot();
        if condition(&snapshot) {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "не дождались состояния: {snapshot:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn stage_memory_continues_across_a_named_recording_gap() {
    let dir = TestDir::new("gap-memory");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.5), defaults()]);
    for index in 0..4 {
        run_frame(
            &mut kit,
            &mut series,
            index,
            index == 0,
            None,
            &QUALITY_BOTH,
            IspPath::Quality,
        )
        .unwrap();
    }
    // Кадр с индексом 2 записан после пропуска, но он следующий по порядку: память набрала все 4 кадра.
    assert!(
        series.sides.memory_report(IspPath::Quality).contains(&(
            SideSource::SetA,
            ECHO.id,
            lab_stages::StageMemoryState::Holding { frames: 4 }
        )),
        "{:?}",
        series.sides.memory_report(IspPath::Quality)
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn a_side_that_missed_a_frame_restarts_its_memory_instead_of_mixing_non_neighbours() {
    let dir = TestDir::new("side-continuity");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.75), defaults()]);
    run_frame(&mut kit, &mut series, 0, true, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    run_frame(&mut kit, &mut series, 1, false, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    // Кадр 2 сравнение показывало без набора A (например, «только продукт»): A его не видела.
    run_frame(
        &mut kit,
        &mut series,
        2,
        false,
        None,
        &[SideSource::Product],
        IspPath::Quality,
    )
    .unwrap();
    // Кадр 3 снова с A, без просьбы сбросить: память A — с кадра 1, это не сосед, поэтому она начинается заново.
    run_frame(&mut kit, &mut series, 3, false, None, &QUALITY_BOTH, IspPath::Quality).unwrap();
    assert_eq!(
        side_pixels(&series, SideSource::SetA),
        side_pixels(&series, SideSource::Product),
        "память набора A смешала кадр 3 с кадром 1"
    );
    assert_no_validation_errors(&kit);
}
