//! Приборы продукта на стенде: счётчики стенда равны CPU-эталону `scope-model` по независимо прочитанной картинке
//! стороны, приборы следуют за выбранной стороной, а выключенные ничего не считают.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use scope_model::{HorizontalOrder, ScopeCounters, ShownCodes, accumulate};

use super::api::{Comparison, IspPath, ScopesTarget, SideSource};
use super::core_tests::{assert_no_validation_errors, defaults, echo, kit_or_skip, open, plan, side_pixels};
use super::frame_job::{GpuKit, OpenSeries, run_frame};
use crate::gpu::stand_scopes::{Instrumentation, SCOPE_PICTURE_HEIGHT, SCOPE_PICTURE_WIDTH};
use crate::test_series::{HEIGHT, TestDir, WIDTH};

const BOTH_SIDES: [SideSource; 2] = [SideSource::Product, SideSource::SetA];

/// Эталон: счётчики `scope-model` по картинке стороны, прочитанной с GPU независимо от приборов стенда.
fn cpu_counters(kit: &GpuKit, series: &OpenSeries, source: SideSource, which: Instrumentation) -> ScopeCounters {
    let pixels = side_pixels(series, source);
    let shown = ShownCodes::from_display_rgba(WIDTH, HEIGHT, &pixels, HorizontalOrder::AsStored).unwrap();
    let rule = kit.scopes.rule(which);
    let settings = kit.scopes.settings();
    accumulate(&shown, rule.planned_samples(WIDTH, HEIGHT, settings).steps(), rule).unwrap()
}

fn run_with_scopes(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    index: u64,
    reset: bool,
    target: ScopesTarget,
) -> super::frame_job::FrameOutcome {
    let mut frame_plan = plan(Comparison::before_after(), 1 + index);
    frame_plan.scopes = target;
    run_frame(
        kit,
        series,
        index,
        reset,
        Some(frame_plan),
        &BOTH_SIDES,
        IspPath::Quality,
    )
    .unwrap()
}

#[test]
fn stand_scope_counters_equal_the_cpu_reference_of_the_shown_side_for_both_instruments() {
    let dir = TestDir::new("scopes-equal");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.6), defaults()]);
    run_with_scopes(&mut kit, &mut series, 0, true, ScopesTarget::Side(SideSource::SetA));
    let outcome = run_with_scopes(&mut kit, &mut series, 1, false, ScopesTarget::Side(SideSource::SetA));
    for which in [Instrumentation::Histogram, Instrumentation::Waveform] {
        let gpu = kit.scopes.read_counters_blocking(which).unwrap();
        let cpu = cpu_counters(&kit, &series, SideSource::SetA, which);
        assert_eq!(
            gpu, cpu,
            "{which:?}: счётчики GPU разошлись с эталоном по картинке набора A"
        );
        assert!(cpu.total() > 0, "{which:?}: прибор ничего не сосчитал");
    }
    // Картинки приборов дошли до окна: нужного размера и не пустые.
    let pictures = outcome.scopes.expect("приборы просили");
    for picture in [&pictures.histogram, &pictures.waveform] {
        assert_eq!(
            (picture.extent.width, picture.extent.height),
            (SCOPE_PICTURE_WIDTH, SCOPE_PICTURE_HEIGHT)
        );
        assert_eq!(
            picture.rgba8.len(),
            (SCOPE_PICTURE_WIDTH * SCOPE_PICTURE_HEIGHT * 4) as usize
        );
        let drawn = picture.rgba8.chunks_exact(4).filter(|pixel| pixel[3] > 0).count();
        assert!(drawn > 100, "на картинке прибора нарисовано {drawn} пикселей");
    }
    assert_no_validation_errors(&kit);
}

#[test]
fn scopes_follow_the_chosen_side_and_off_computes_nothing() {
    let dir = TestDir::new("scopes-side");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.8), defaults()]);
    run_with_scopes(&mut kit, &mut series, 0, true, ScopesTarget::Off);
    let off = run_with_scopes(&mut kit, &mut series, 1, false, ScopesTarget::Off);
    assert!(off.scopes.is_none(), "выключенные приборы отдали картинки");

    let on_set = run_with_scopes(&mut kit, &mut series, 2, false, ScopesTarget::Side(SideSource::SetA));
    assert!(on_set.scopes.is_some());
    let set_counters = kit.scopes.read_counters_blocking(Instrumentation::Waveform).unwrap();
    assert_eq!(
        set_counters,
        cpu_counters(&kit, &series, SideSource::SetA, Instrumentation::Waveform)
    );

    run_with_scopes(&mut kit, &mut series, 2, false, ScopesTarget::Side(SideSource::Product));
    let product_counters = kit.scopes.read_counters_blocking(Instrumentation::Waveform).unwrap();
    assert_eq!(
        product_counters,
        cpu_counters(&kit, &series, SideSource::Product, Instrumentation::Waveform),
        "приборы по продукту посчитали не его картинку"
    );
    assert_ne!(
        product_counters, set_counters,
        "эхо менялось, а приборы двух сторон совпали"
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn scopes_need_the_side_even_when_the_comparison_does_not_show_it() {
    use crate::engine::sides::Sides;
    let single_b = Comparison {
        left: SideSource::Product,
        right: SideSource::SetB,
        layout: crate::view::ComparisonLayout::Single(crate::view::Side::Right),
    };
    assert_eq!(
        Sides::needed_with_scopes(IspPath::Quality, &single_b, Some(SideSource::SetA)),
        vec![SideSource::SetB, SideSource::SetA]
    );
    assert_eq!(
        Sides::needed_with_scopes(IspPath::Quality, &single_b, Some(SideSource::SetB)),
        vec![SideSource::SetB]
    );
    // На пути видоискателя приборов продукта нет: сторона приборов не добавляется, считается только показанная.
    assert_eq!(
        Sides::needed_with_scopes(IspPath::Viewfinder, &single_b, Some(SideSource::SetA)),
        vec![SideSource::SetB]
    );
}

/// Приборы на кадре настоящей серии (`ISP_LAB_REAL_SERIES`, например полный кадр 12 Мп): входные размеры и лимиты
/// dispatch на 256×192 не видны. Счётчики GPU сверяются с эталоном `scope-model` по независимо прочитанной картинке.
#[test]
#[ignore = "нужна настоящая серия: каталог в ISP_LAB_REAL_SERIES"]
fn real_series_scope_counters_equal_the_cpu_reference() {
    let Ok(directory) = std::env::var("ISP_LAB_REAL_SERIES") else {
        panic!("ISP_LAB_REAL_SERIES не задана");
    };
    let dir = TestDir::new("scopes-real");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = OpenSeries::open(
        std::path::Path::new(&directory),
        [echo(0.5), defaults()],
        isp_vulkan::quality::StreamGeneration(1),
    )
    .unwrap()
    .0;
    let extent = series.isp.layout().output_extent();
    run_with_scopes(&mut kit, &mut series, 0, true, ScopesTarget::Side(SideSource::SetA));
    let pixels = side_pixels(&series, SideSource::SetA);
    let shown = ShownCodes::from_display_rgba(extent.width, extent.height, &pixels, HorizontalOrder::AsStored).unwrap();
    for which in [Instrumentation::Histogram, Instrumentation::Waveform] {
        let rule = kit.scopes.rule(which);
        let cpu = accumulate(
            &shown,
            rule.planned_samples(extent.width, extent.height, kit.scopes.settings())
                .steps(),
            rule,
        )
        .unwrap();
        let gpu = kit.scopes.read_counters_blocking(which).unwrap();
        assert_eq!(
            gpu, cpu,
            "{which:?}: на кадре {}×{} счётчики разошлись",
            extent.width, extent.height
        );
        eprintln!(
            "{which:?}: {}×{}, отсчётов в приборе {}",
            extent.width,
            extent.height,
            cpu.total()
        );
    }
}
