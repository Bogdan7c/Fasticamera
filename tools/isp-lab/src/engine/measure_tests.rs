//! Меры шумодава на стенде, на настоящем GPU: синтетическая серия 256×192 через `SeriesWriter`, кадры идут через
//! набор A тем же `run_frame`, что в окне; результат — таблица по зонам яркости.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use denoise_metrics::{Measurement, Zone};
use isp_vulkan::quality::StreamGeneration;
use lab_stages::SettingsSet;
use lab_stages::stages::passthrough::STAGE as PASSTHROUGH;

use super::api::{IspPath, SideSource};
use super::core_tests::{assert_no_validation_errors, defaults, echo, enabled, kit_or_skip};
use super::frame_job::{OpenSeries, run_frame};
use super::measure_api::{MeasurePhase, MeasureProgress, MeasureRequest, MeasureTable, ZoneRow};
use super::measure_job::{MeasureControl, MeasureEnd, MeasureJobError, run_measures};
use crate::gpu::mosaic_tap::TapDemand;
use crate::test_series::{TestDir, write_long_series};

const SERIES_FRAMES: u64 = 12;

/// Управление работой в тесте: записывает отчёты, может попросить стоп после `stop_after` отчётов.
struct Recorder {
    reports: Vec<MeasureProgress>,
    stop_after: Option<usize>,
}

impl Recorder {
    fn running_to_the_end() -> Self {
        Self {
            reports: Vec::new(),
            stop_after: None,
        }
    }
}

impl MeasureControl for Recorder {
    fn should_stop(&mut self) -> bool {
        self.stop_after.is_some_and(|limit| self.reports.len() >= limit)
    }

    fn report(&mut self, progress: MeasureProgress) {
        self.reports.push(progress);
    }
}

fn open_long(dir: &TestDir, settings: [SettingsSet; 2]) -> OpenSeries {
    let series_dir = write_long_series(dir.path(), "20261129-130000_cam2", SERIES_FRAMES);
    OpenSeries::open(&series_dir, settings, StreamGeneration(1)).unwrap().0
}

fn finished(end: MeasureEnd) -> MeasureTable {
    match end {
        MeasureEnd::Finished(table) => *table,
        MeasureEnd::Interrupted(progress) => panic!("работу прервали на {progress:?}"),
    }
}

/// Строки зон, где мера определена.
fn rows(table: &MeasureTable) -> Vec<(Zone, ZoneRow)> {
    Zone::ALL
        .into_iter()
        .filter_map(|zone| match table.zone(zone) {
            Measurement::Value(row) => Some((zone, *row)),
            Measurement::Unavailable(_) => None,
        })
        .collect()
}

fn share(row: &ZoneRow) -> f64 {
    *row.luma_noise.remaining_share.as_value().expect("шум «до» не нулевой")
}

#[test]
fn an_empty_stage_keeps_all_the_noise_and_all_the_texture() {
    let dir = TestDir::new("measure-passthrough");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_long(&dir, [enabled(PASSTHROUGH.id), defaults()]);
    let mut control = Recorder::running_to_the_end();
    let table = finished(run_measures(&mut kit, &mut series, MeasureRequest::default(), &mut control).unwrap());

    assert_eq!((table.measured_frames, table.reference_frames), (6, 6));
    assert_eq!(table.flicker_pairs, 5);
    let rows = rows(&table);
    assert!(!rows.is_empty(), "ни одна зона не измерена");
    for (zone, row) in &rows {
        assert!(
            (share(row) - 1.0).abs() < 1e-9,
            "{zone:?}: пустая стадия убрала шум: {}",
            share(row)
        );
        let texture = *row.texture_retention.as_value().unwrap_or(&1.0);
        assert!((0.8..1.3).contains(&texture), "{zone:?}: фактура {texture}");
    }
    // Ход виден: сначала эталон 6 кадров, потом измерение 6 кадров, по порядку.
    let reference = control
        .reports
        .iter()
        .filter(|report| report.phase == MeasurePhase::Reference)
        .map(|report| report.done)
        .collect::<Vec<_>>();
    let measuring = control
        .reports
        .iter()
        .filter(|report| report.phase == MeasurePhase::Measuring)
        .map(|report| report.done)
        .collect::<Vec<_>>();
    assert_eq!(reference, [0, 1, 2, 3, 4, 5]);
    assert_eq!(measuring, [0, 1, 2, 3, 4, 5]);
    assert_eq!(control.reports.len(), 12);
    assert_no_validation_errors(&kit);
}

#[test]
fn averaging_with_the_previous_frame_lowers_the_luma_noise_and_the_flicker() {
    let dir = TestDir::new("measure-echo");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut plain = open_long(&dir, [enabled(PASSTHROUGH.id), defaults()]);
    let plain_table = finished(
        run_measures(
            &mut kit,
            &mut plain,
            MeasureRequest::default(),
            &mut Recorder::running_to_the_end(),
        )
        .unwrap(),
    );
    let dir_echo = TestDir::new("measure-echo-series");
    let mut echoing = open_long(&dir_echo, [echo(0.8), defaults()]);
    let echo_table = finished(
        run_measures(
            &mut kit,
            &mut echoing,
            MeasureRequest::default(),
            &mut Recorder::running_to_the_end(),
        )
        .unwrap(),
    );
    let mut compared = 0;
    for (zone, plain_row) in rows(&plain_table) {
        let Measurement::Value(echo_row) = echo_table.zone(zone) else {
            continue;
        };
        let (plain_share, echo_share) = (share(&plain_row), share(echo_row));
        assert!(
            echo_share < plain_share - 0.15,
            "{zone:?}: эхо 0,8 не сбило шум яркости: {echo_share} против {plain_share}"
        );
        if let (Measurement::Value(plain_flicker), Measurement::Value(echo_flicker)) =
            (plain_row.flicker, echo_row.flicker)
        {
            assert!(
                echo_flicker.after_luma < plain_flicker.after_luma,
                "{zone:?}: мерцание после эхо {} не ниже {}",
                echo_flicker.after_luma,
                plain_flicker.after_luma
            );
            // «До» не зависит от набора: те же кадры — то же мерцание «до».
            assert!(
                (echo_flicker.before_luma - plain_flicker.before_luma).abs() <= plain_flicker.before_luma * 1e-6,
                "{zone:?}: мерцание «до» разошлось"
            );
        }
        compared += 1;
    }
    assert!(compared > 0, "нечего сравнивать: нет общих измеренных зон");
    assert_no_validation_errors(&kit);
}

#[test]
fn stopping_midway_returns_the_progress_without_a_table_and_leaves_the_engine_usable() {
    let dir = TestDir::new("measure-stop");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_long(&dir, [echo(0.5), defaults()]);
    let mut control = Recorder {
        reports: Vec::new(),
        // 6 кадров эталона + 2 измеряемых кадра, и стоп.
        stop_after: Some(8),
    };
    let end = run_measures(&mut kit, &mut series, MeasureRequest::default(), &mut control).unwrap();
    match end {
        MeasureEnd::Interrupted(progress) => {
            assert_eq!(progress.phase, MeasurePhase::Measuring);
            assert_eq!(progress.done, 2, "остановили после двух измеренных кадров");
        }
        MeasureEnd::Finished(_) => panic!("прерванная работа выдала таблицу"),
    }
    // Срез снят, а сторона набора работает дальше как обычно.
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    assert_eq!(tap.demand(), TapDemand::Off);
    run_frame(
        &mut kit,
        &mut series,
        0,
        true,
        None,
        &[SideSource::SetA],
        IspPath::Quality,
    )
    .unwrap();
    assert_no_validation_errors(&kit);
}

#[test]
fn a_series_with_too_few_frames_is_refused_before_any_frame_is_processed() {
    let dir = TestDir::new("measure-short");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_long(&dir, [defaults(), defaults()]);
    let mut control = Recorder::running_to_the_end();
    let request = MeasureRequest {
        measured_frames: Some(SERIES_FRAMES - 1),
        ..MeasureRequest::default()
    };
    let error = run_measures(&mut kit, &mut series, request, &mut control).unwrap_err();
    assert!(matches!(error, MeasureJobError::TooFewFrames { .. }), "{error}");
    assert!(control.reports.is_empty(), "кадры обрабатывались до отказа");
}

/// Живой прогон на настоящей серии из каталога `ISP_LAB_REAL_SERIES` (по умолчанию не запускается:
/// `ISP_LAB_REAL_SERIES=<каталог> cargo test --release real_series -- --ignored --nocapture`). Печатает таблицу и время.
#[test]
#[ignore = "нужна настоящая серия: каталог в ISP_LAB_REAL_SERIES"]
fn real_series_measures_finish_and_print_the_timing() {
    let Ok(directory) = std::env::var("ISP_LAB_REAL_SERIES") else {
        panic!("ISP_LAB_REAL_SERIES не задана");
    };
    let measured = std::env::var("ISP_LAB_REAL_MEASURED")
        .ok()
        .and_then(|text| text.parse().ok());
    let reference = std::env::var("ISP_LAB_REAL_REFERENCE")
        .ok()
        .and_then(|text| text.parse().ok());
    let dir = TestDir::new("measure-real");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = OpenSeries::open(
        std::path::Path::new(&directory),
        [echo(0.5), defaults()],
        StreamGeneration(1),
    )
    .unwrap()
    .0;
    let started = std::time::Instant::now();
    let mut control = Recorder::running_to_the_end();
    let request = MeasureRequest {
        measured_frames: measured,
        reference_frames: reference,
    };
    let table = finished(run_measures(&mut kit, &mut series, request, &mut control).unwrap());
    eprintln!(
        "ВСЕГО {:.1} с, кадров в отчётах {}, на измеряемый кадр {:.0} мс",
        started.elapsed().as_secs_f64(),
        control.reports.len(),
        table.milliseconds_per_measured_frame
    );
    for zone in Zone::ALL {
        eprintln!("{zone:?}: {:?}", table.zone(zone));
    }
}
