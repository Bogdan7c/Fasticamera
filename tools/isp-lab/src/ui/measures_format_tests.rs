//! Тесты подписей таблицы мер: на настоящей таблице (из мер `denoise-metrics`), а не на заготовленных строках.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use denoise_metrics::{CfaLayout, FlickerAccumulator, FrameMeter, MeasureSettings, MosaicPlane, ReferenceBuilder};

use super::*;
use crate::engine::measure_api::MeasureConditions;

const WIDTH: usize = 96;
const HEIGHT: usize = 64;

fn gradient_plane(offset: f32, wobble: f32) -> MosaicPlane {
    let samples = (0..HEIGHT)
        .flat_map(|y| {
            (0..WIDTH).map(move |x| {
                let t = x as f32 / WIDTH as f32;
                0.9 * t * t + offset + wobble * (((x * 7 + y * 13) % 5) as f32 - 2.0)
            })
        })
        .collect();
    MosaicPlane::new(WIDTH, HEIGHT, CfaLayout::Bggr, samples).unwrap()
}

/// Настоящая таблица: эталон из 8 кадров, 4 измеренных; «после» = «до» + 0,01 (сдвиг яркости).
fn real_table() -> MeasureTable {
    let mut builder = ReferenceBuilder::new();
    for frame in 0..8 {
        builder
            .add_frame(&gradient_plane(0.0, 0.001 * (frame % 3) as f32))
            .unwrap();
    }
    let reference = builder.finish().unwrap();
    let settings = MeasureSettings::default();
    let meter = FrameMeter::new(&reference, settings).unwrap();
    let mut flicker_before = FlickerAccumulator::new(&reference, &settings.zone_thresholds).unwrap();
    let mut flicker_after = FlickerAccumulator::new(&reference, &settings.zone_thresholds).unwrap();
    let mut frames = Vec::new();
    for frame in 0..4 {
        let before = gradient_plane(0.0, 0.002 * (frame % 3) as f32);
        let after = gradient_plane(0.01, 0.002 * (frame % 3) as f32);
        frames.push(meter.measure(&before, &after).unwrap());
        flicker_before.add_frame(&before).unwrap();
        flicker_after.add_frame(&after).unwrap();
    }
    crate::engine::measure_table::build_table(
        MeasureConditions {
            measured_frames: 4,
            reference_frames: 8,
            flicker_pairs: 3,
            gaps_in_measured_frames: 1,
            milliseconds_per_measured_frame: 41.4,
        },
        &frames,
        &flicker_before.finish().unwrap(),
        &flicker_after.finish().unwrap(),
    )
}

#[test]
fn every_line_has_a_cell_for_each_zone_and_a_hint() {
    let lines = measure_lines(&real_table());
    assert_eq!(lines.len(), 10);
    for line in &lines {
        assert!(
            !line.label.is_empty() && line.hint.len() > 20,
            "{}: нет подсказки",
            line.label
        );
        assert!(
            line.cells.iter().all(|cell| !cell.is_empty()),
            "{}: пустая ячейка",
            line.label
        );
    }
}

#[test]
fn the_luma_shift_cell_shows_the_injected_shift_with_a_sign_and_a_comma() {
    let table = real_table();
    let lines = measure_lines(&table);
    let shift = lines.iter().find(|line| line.label == "Сдвиг яркости").unwrap();
    let midtones = &shift.cells[Zone::Midtones.index()];
    assert!(
        midtones.starts_with("+1,0"),
        "сдвиг +0,01 белого показан как «{midtones}»"
    );
    assert!(midtones.contains("% от среднего"), "{midtones}");
    assert!(!midtones.contains('.'), "десятичная точка вместо запятой: {midtones}");
}

#[test]
fn unavailable_measures_are_words_not_numbers() {
    // Тёмная сцена: света и середина пусты.
    let samples = vec![0.004; WIDTH * HEIGHT];
    let plane = MosaicPlane::new(WIDTH, HEIGHT, CfaLayout::Bggr, samples).unwrap();
    let mut builder = ReferenceBuilder::new();
    builder.add_frame(&plane).unwrap();
    builder.add_frame(&plane).unwrap();
    let reference = builder.finish().unwrap();
    let settings = MeasureSettings::default();
    let meter = FrameMeter::new(&reference, settings).unwrap();
    let frame = meter.measure(&plane, &plane).unwrap();
    let mut flicker = FlickerAccumulator::new(&reference, &settings.zone_thresholds).unwrap();
    flicker.add_frame(&plane).unwrap();
    flicker.add_frame(&plane).unwrap();
    let report = flicker.finish().unwrap();
    let again = {
        let mut accumulator = FlickerAccumulator::new(&reference, &settings.zone_thresholds).unwrap();
        accumulator.add_frame(&plane).unwrap();
        accumulator.add_frame(&plane).unwrap();
        accumulator.finish().unwrap()
    };
    let table = crate::engine::measure_table::build_table(
        MeasureConditions {
            measured_frames: 1,
            reference_frames: 2,
            flicker_pairs: 1,
            gaps_in_measured_frames: 0,
            milliseconds_per_measured_frame: 1.0,
        },
        &[frame],
        &report,
        &again,
    );
    for line in measure_lines(&table) {
        assert_eq!(line.cells[Zone::Highlights.index()], "нет отсчётов", "{}", line.label);
    }
    assert!(zone_header(&table, Zone::Highlights).contains("нет отсчётов"));
}

#[test]
fn conditions_progress_and_state_texts_are_russian_and_honest_about_an_interrupted_run() {
    let table = real_table();
    let conditions = conditions_line(&table);
    assert!(conditions.contains("Измерено 4 кадра"), "{conditions}");
    assert!(conditions.contains("41 мс на кадр"), "{conditions}");
    assert!(conditions.contains("1 пропуск записи"), "{conditions}");

    let progress = MeasureProgress {
        phase: MeasurePhase::Measuring,
        done: 3,
        total: 6,
    };
    assert_eq!(progress_text(progress), "Меряем: 3 из 6");
    assert!((progress_fraction(progress) - 0.75).abs() < 1e-6);
    let start = MeasureProgress {
        phase: MeasurePhase::Reference,
        done: 0,
        total: 6,
    };
    assert_eq!(progress_fraction(start), 0.0);

    assert_eq!(state_text(&MeasuresState::Idle), None);
    let interrupted = state_text(&MeasuresState::Interrupted(progress)).unwrap();
    assert!(
        interrupted.contains("прерван") && interrupted.contains("таблицы нет"),
        "{interrupted}"
    );
    assert!(
        state_text(&MeasuresState::Failed("мало кадров".into()))
            .unwrap()
            .contains("мало кадров")
    );
    assert_eq!(state_text(&MeasuresState::Running(progress)).unwrap(), "Меряем: 3 из 6");
}
