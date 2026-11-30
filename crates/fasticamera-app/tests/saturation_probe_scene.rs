//! Группа стенда насыщения `scene_probe` (сессия 04a, находка аудита S1-02) на настоящем GPU ПК (RADV, полная
//! validation) через раннер.
//!
//! Что проверяется (результат, а не вызов):
//! * сцена каталога доходит до работы: видоискатель и V4 на пробнике дают ДРУГОЙ отпечаток выхода, чем те же работы на
//!   «натуре» (если исполнитель молча гонит «натуру», отпечатки совпадут);
//! * пара пробника «без выходного сжатия охвата → продукт» сравнивается и показывает НЕнулевое отличие (Δ ≥ 1 у части
//!   пикселей): сравнение на пробнике видит стадию насыщенных цветов;
//! * за прогон ни одна работа группы не создала пайплайн (счётчик есть у всех, в том числе у V4);
//! * сцена, которую вид работы не умеет (пробник у показа), — провал сборки с причиной, а не тихая «натура».

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

use std::time::Duration;

use camera_contract::lens_shading::LensShadingCalibrations;
use fasticamera::camera_screen_config::CameraScreenConfig;
use fasticamera::look_service::LookHandle;
use fasticamera::look_startup::catalog_environment;
use fasticamera::power_measurement::ThermalSnapshot;
use fasticamera::saturation_bench::catalog::{BenchScene, CatalogEntry, WorkloadGroup, find_entry, group_entries};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::gpu_executor::GpuWorkloadExecutor;
use fasticamera::saturation_bench::inputs::{InputSources, ProductInputs, gather_inputs};
use fasticamera::saturation_bench::report::{FailureKind, RowOutcome, RunSummary, WorkloadRow};
use fasticamera::saturation_bench::runner::{BenchRunner, PauseOutcome, RunClock, RunEvent, ThermalProbe};
use fasticamera::saturation_bench::screen_scene::SurfaceSizePx;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::saturation::{CancelToken, SaturationConfig};
use gpu_vulkan::swapchain::FramesInFlight;
use gpu_vulkan::validation::ValidationMode;
use isp_vulkan::saturation::{
    SENSOR_BLACK_CODE, SENSOR_WHITE_CODE, SceneContent, ViewfinderSaturationConfig, synthesize_raw10,
};
use look_presets::PresetStoreConfig;
use render_loop::config::RenderLoopConfig;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

/// Входы продукта без камеры: запасной сенсор, без карты теней, библиотека пресетов в памяти.
fn product_inputs() -> ProductInputs {
    let render = RenderLoopConfig::default();
    let look = LookHandle::in_memory(&PresetStoreConfig::default(), &catalog_environment(&render)).expect("библиотека");
    let screen = CameraScreenConfig::default();
    let lens_shading = LensShadingCalibrations::none();
    gather_inputs(&InputSources {
        engine_status: None,
        lens_shading: &lens_shading,
        render_config: &render,
        look: Some(&look),
        screen: &screen,
    })
}

struct NoPause;

impl RunClock for NoPause {
    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
    fn pause(&self, _duration: Duration, _cancel: &CancelToken) -> PauseOutcome {
        PauseOutcome::Elapsed
    }
}

struct NoThermal;

impl ThermalProbe for NoThermal {
    fn snapshot(&self) -> ThermalSnapshot {
        ThermalSnapshot {
            status: None,
            headroom: None,
            error: Some("на ПК теплового сервиса нет".to_owned()),
        }
    }
}

fn gpu_context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. Установите {SKIP_ENV}=1, чтобы пропустить GPU-тесты осознанно"),
    }
}

/// Прогон работ через раннер (окно короткое: нужны картинки и отпечатки, а не точная цена).
fn run_entries(context: &GpuContext, entries: &[&'static CatalogEntry]) -> RunSummary {
    let bench = SaturationConfig {
        frames_in_flight: FramesInFlight::new(2).unwrap(),
        warmup: Duration::from_millis(100),
        measure: Duration::from_millis(200),
        timeline_step: Duration::from_millis(100),
        fence_timeout: Duration::from_secs(30),
    };
    let mut executor = GpuWorkloadExecutor::new(context.clone(), product_inputs(), bench, SurfaceSizePx::ONEPLUS_11);
    let mut observer = |_event: RunEvent| {};
    let summary = BenchRunner {
        executor: &mut executor,
        clock: &NoPause,
        thermal: &NoThermal,
        observer: &mut observer,
        cooldown_between: Duration::ZERO,
    }
    .run(entries, &CancelToken::new());
    drop(executor);
    summary
}

fn row<'a>(summary: &'a RunSummary, name: &str) -> &'a WorkloadRow {
    summary.rows.iter().find(|row| row.name == name).expect("строка работы")
}

/// Части отпечатка строки (`метка → отпечаток`) и заметка о кадре; паника с причиной, если отпечатка нет.
fn digest_parts(summary: &RunSummary, name: &str) -> (Vec<(&'static str, String)>, String) {
    match row(summary, name)
        .digest
        .as_ref()
        .unwrap_or_else(|| panic!("{name}: нет дайджеста"))
    {
        DigestOutcome::Computed { parts, frame_note, .. } => (
            parts.iter().map(|part| (part.label, part.digest.clone())).collect(),
            frame_note.clone().unwrap_or_default(),
        ),
        DigestOutcome::Unavailable { reason } => panic!("{name}: дайджест недоступен: {reason}"),
    }
}

/// Отпечаток части `label` выхода строки.
fn part(summary: &RunSummary, name: &str, label: &str) -> String {
    digest_parts(summary, name)
        .0
        .into_iter()
        .find(|(part_label, _)| *part_label == label)
        .unwrap_or_else(|| panic!("{name}: нет части {label}"))
        .1
}

/// Число пикселей с отличием ≥ 1 из заметки `diff_vs=…: … Δ≥1: N, …`.
fn pixels_differing_by_at_least_one(note: &str) -> u64 {
    let after = note
        .split("Δ≥1: ")
        .nth(1)
        .unwrap_or_else(|| panic!("в заметке нет отчёта об отличии: {note}"));
    after
        .split(|symbol: char| !symbol.is_ascii_digit())
        .next()
        .and_then(|digits| digits.parse().ok())
        .unwrap_or_else(|| panic!("число после «Δ≥1:» не разобрано: {note}"))
}

#[test]
fn probe_works_see_another_frame_than_natural_and_the_probe_pair_reports_a_real_difference() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    // Работы «натуры» для сравнения отпечатков — первыми, затем вся группа пробника по порядку каталога.
    let mut entries: Vec<&'static CatalogEntry> =
        vec![find_entry("viewfinder").unwrap(), find_entry("headroom_v4").unwrap()];
    entries.extend(group_entries(WorkloadGroup::SceneProbe));

    let summary = run_entries(&context, &entries);

    for row in &summary.rows {
        assert!(
            matches!(row.outcome, RowOutcome::Measured { .. }),
            "{}: нет цифры: {:?}",
            row.name,
            row.outcome
        );
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
        assert_eq!(row.verdict_word(), "ok", "{}: {:?}", row.name, row.violation());
    }
    // Сцена дошла до работы: тот же проход на пробнике видит другой кадр.
    assert_ne!(
        part(&summary, "viewfinder_probe", "image"),
        part(&summary, "viewfinder", "image"),
        "видоискатель на пробнике обязан дать другую картинку, чем на «натуре»"
    );
    assert_ne!(
        part(&summary, "headroom_v4_probe", "output"),
        part(&summary, "headroom_v4", "output"),
        "V4 на пробнике обязан дать другой выход, чем на «натуре»"
    );
    // Пара пробника сравнилась и отличие ненулевое.
    let (_, note) = digest_parts(&summary, "viewfinder_probe_without_output_gamut_compression");
    assert!(note.contains("diff_vs=viewfinder_probe:"), "{note}");
    let differing = pixels_differing_by_at_least_one(&note);
    println!("\nПара пробника на {}: {note}", context.capabilities().device_name);
    assert!(
        differing > 0,
        "без выходного сжатия охвата пробник обязан отличаться: {note}"
    );

    // Та же пара на «натуре» (подставные строки с теми же именами и видами, сцена по умолчанию): на ПК (RADV) стадия
    // задевает там ≈ 0,3 % пикселей против ≈ 28 % на пробнике — пробник видит её в ≈ 100 раз шире. Утверждение с
    // запасом в 5 раз: не меньше чем в 20 раз.
    let on_natural: Vec<&'static CatalogEntry> =
        ["viewfinder_probe", "viewfinder_probe_without_output_gamut_compression"]
            .into_iter()
            .map(|name| {
                &*Box::leak(Box::new(CatalogEntry {
                    scene: BenchScene::KindDefault,
                    ..*find_entry(name).unwrap()
                }))
            })
            .collect();
    let natural_summary = run_entries(&context, &on_natural);
    let (_, natural_note) = digest_parts(&natural_summary, "viewfinder_probe_without_output_gamut_compression");
    let natural_differing = pixels_differing_by_at_least_one(&natural_note);
    println!("Та же пара на «натуре»: {natural_note}");
    assert!(
        differing >= 20 * natural_differing,
        "пробник обязан видеть стадию во много раз шире «натуры»: {differing} против {natural_differing}"
    );
    assert_eq!(context.live_objects(), baseline, "все работы освобождены");
}

#[test]
fn a_scene_the_kind_cannot_build_fails_the_build_with_a_reason_instead_of_a_silent_natural_scene() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Подставная строка каталога: показ PHOTO на пробнике (у показа фон — картинка ISP экрана, не сцена каталога).
    let display_on_probe: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
        scene: BenchScene::Probe,
        ..*find_entry("display_photo").unwrap()
    }));

    let summary = run_entries(&context, &[display_on_probe]);

    let RowOutcome::Failed { failure } = &row(&summary, "display_photo").outcome else {
        panic!("ожидался провал сборки: {:?}", summary.rows[0].outcome);
    };
    assert_eq!(failure.kind, FailureKind::BuildFailed);
    assert!(failure.detail.contains("не умеет сцену"), "{}", failure.detail);
    assert_eq!(summary.rows[0].verdict_word(), "build_failed");
}

/// Находка S2-03 через исполнитель: подставная работа без картинки (вид `Compositor`) под именем варианта пары
/// `viewfinder_awb_never_twin` — строка не `ok` (`no_picture`), нарушение и заметка `diff_vs=` говорят «не отдаёт».
#[test]
fn a_pair_member_whose_work_gives_no_picture_gets_no_picture_verdict_and_a_diff_vs_note() {
    let Some(context) = gpu_context_or_skip() else { return };
    let fake_variant: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
        name: "viewfinder_awb_never_twin",
        ..*find_entry("compositor").unwrap()
    }));

    let summary = run_entries(&context, &[fake_variant]);

    let fake = row(&summary, "viewfinder_awb_never_twin");
    assert!(
        matches!(fake.outcome, RowOutcome::Measured { .. }),
        "{:?}",
        fake.outcome
    );
    assert_eq!(fake.verdict_word(), "no_picture");
    assert!(
        fake.violation()
            .is_some_and(|reason| reason.contains("картинку не отдаёт")),
        "{:?}",
        fake.violation()
    );
    let (_, note) = digest_parts(&summary, "viewfinder_awb_never_twin");
    assert!(
        note.starts_with("diff_vs=viewfinder_awb_never:") && note.contains("картинку не отдаёт"),
        "{note}"
    );
}

/// Что в кадре RAW10 сцены (счёт по отсчётам и ячейкам RGGB 2×2).
#[derive(Debug)]
struct SceneCoverage {
    /// Отсчётов на белом коде сенсора (пересвет АЦП).
    white_code_samples: usize,
    /// Отсчётов у самого чёрного (не дальше [`DEEP_SHADOW_CODES`] кодов от чёрного уровня).
    deep_shadow_samples: usize,
    /// Ячеек 2×2 с насыщенным цветом: (max − min) / max каналов над чёрным ≥ [`SATURATED_SPREAD`].
    saturated_cells: usize,
}

/// «Глубокая тень» — не дальше этого числа кодов от чёрного уровня (≈ 0,4 % размаха).
const DEEP_SHADOW_CODES: u16 = 4;
/// Порог насыщенности ячейки: самый слабый канал меньше половины самого сильного.
const SATURATED_SPREAD: f64 = 0.5;
/// Ниже этого сигнала (кодов над чёрным, ≈ 13 % размаха) цвет ячейки не считается: в тенях отношение каналов — шум
/// (у «натуры» шум ±1,2 % размаха плюс наклон CFA до 2 % дают «цвет» у самого чёрного угла).
const MIN_CELL_SIGNAL_CODES: f64 = 128.0;

/// Счёт покрытия сцены `content` в кадре того размера, на котором её гонит видоискатель стенда.
fn coverage(content: SceneContent) -> SceneCoverage {
    let size = ViewfinderSaturationConfig::default().frame_size;
    let frame = synthesize_raw10(size, content, 0).expect("кадр сцены");
    let sample = |x: u32, y: u32| frame.samples[(y * frame.width + x) as usize];
    let above_black = |code: u16| f64::from(code.saturating_sub(SENSOR_BLACK_CODE));
    let mut saturated_cells = 0;
    for cell_y in 0..frame.height / 2 {
        for cell_x in 0..frame.width / 2 {
            let (x, y) = (cell_x * 2, cell_y * 2);
            // Мозаика RGGB (как у пробника и видоискателя стенда): R, G, G, B.
            let red = above_black(sample(x, y));
            let green = (above_black(sample(x + 1, y)) + above_black(sample(x, y + 1))) / 2.0;
            let blue = above_black(sample(x + 1, y + 1));
            let strongest = red.max(green).max(blue);
            let weakest = red.min(green).min(blue);
            if strongest >= MIN_CELL_SIGNAL_CODES && (strongest - weakest) / strongest >= SATURATED_SPREAD {
                saturated_cells += 1;
            }
        }
    }
    SceneCoverage {
        white_code_samples: frame.samples.iter().filter(|&&code| code == SENSOR_WHITE_CODE).count(),
        deep_shadow_samples: frame
            .samples
            .iter()
            .filter(|&&code| code <= SENSOR_BLACK_CODE + DEEP_SHADOW_CODES)
            .count(),
        saturated_cells,
    }
}

/// Нужда пробника по СОДЕРЖИМОМУ сцены (аудит 01, S1-02): на кадре стенда у пробника есть пересвет АЦП, глубокие тени и
/// насыщенные цвета, а у «натуры» видоискателя (сцена по умолчанию работы) нет ни пересвета (максимум ≈ 1015 < 1023), ни
/// насыщенных цветов, а глубоких теней — на два порядка меньше (только тёмные клетки у угла). Без GPU. То же на кадре 256×192 —
/// `isp_vulkan::saturation::scene::tests::probe_scene_spans_the_whole_sensor_range_with_clipped_whites`.
#[test]
fn the_probe_holds_clipped_whites_deep_shadows_and_saturated_colors_that_the_natural_scene_lacks() {
    let natural_content = ViewfinderSaturationConfig::default().content;
    assert!(
        matches!(natural_content, SceneContent::Natural { .. }),
        "{natural_content:?}"
    );
    let natural = coverage(natural_content);
    let probe = coverage(SceneContent::Probe);
    println!("\nПокрытие сцен на кадре стенда: «натура» {natural:?}, пробник {probe:?}");
    assert_eq!(natural.white_code_samples, 0, "в «натуре» нет отсчётов на белом коде");
    assert_eq!(natural.saturated_cells, 0, "в «натуре» нет насыщенных цветов");
    assert!(probe.white_code_samples > 0 && probe.saturated_cells > 0, "{probe:?}");
    assert!(
        probe.deep_shadow_samples > 0 && probe.deep_shadow_samples >= 100 * natural.deep_shadow_samples,
        "глубоких теней у пробника на два порядка больше: {probe:?} против {natural:?}"
    );
}
