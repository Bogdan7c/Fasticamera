//! Допуски на целое: через настоящий файл допусков и те же два журнала, что и остальная сверка.

use serde_json::{Value, json};

use super::*;

/// Дописывает в записи кадров вида `kind` поле `key`, значение — по номеру кадра.
fn with_field(kind: &'static str, key: &'static str, value: impl Fn(usize) -> Value + 'static) -> Change {
    Box::new(move |lines| {
        for frame in 0..FRAMES {
            line_of(lines, kind, frame)[key] = value(frame);
        }
    })
}

/// Правило записи `denoise_align` проверяется на записи `denoise_frame`: система та же, адресуется по виду записи.
fn renamed(mut bench: Bench, rule_field: &str, field: &str) -> Bench {
    for rule in &mut bench.tolerances.rules {
        if rule.field == rule_field {
            field.clone_into(&mut rule.field);
        }
    }
    bench
}

fn matrix(shift: f64) -> Value {
    json!([[1.0, 0.0, shift], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
}

/// Сводка `denoise_hot` со своими зонами; рядом — сетка шумодава 1000×1000 ячеек.
fn summaries(zones: impl Fn(usize) -> Value + 'static) -> Change {
    let fill = with_field("shader_summary", "zones", zones);
    Box::new(move |lines| {
        fill(lines);
        lines.insert(
            1,
            json!({"k": "shader_summary", "stage": "denoise_temporal", "n": 0, "t": 0,
                   "extent": [1000, 1000], "zones": {}}),
        );
    })
}

fn judged_sums(phone: Value, port: impl Fn(usize) -> Value + 'static) -> SystemReport {
    let mut case = Bench::new();
    case.phone = summaries(move |_| phone.clone());
    case.port = summaries(port);
    system(&case.run(), "sums:denoise_hot").clone()
}

#[test]
fn a_matrix_is_judged_by_the_shift_of_the_frame_corners() {
    for (shift, expected) in [(3.3, SystemVerdict::Matched), (3.4, SystemVerdict::Diverged)] {
        let mut case = renamed(
            Bench::new(),
            "denoise_align.frame_to_anchor",
            "denoise_frame.frame_to_anchor",
        );
        case.phone = with_field("denoise_frame", "frame_to_anchor", |_| matrix(0.0));
        case.port = with_field("denoise_frame", "frame_to_anchor", move |_| matrix(shift));
        assert_eq!(system(&case.run(), "denoise").verdict, expected, "сдвиг {shift}");
    }
}

#[test]
fn tiles_are_judged_by_their_share_of_one_frame() {
    // 8 плиток на кадре: две за порогом — 25 %, три — 37 %.
    for (bad, expected) in [(2, SystemVerdict::Matched), (3, SystemVerdict::Diverged)] {
        let tiles = move |shifted: bool| {
            move |frame: usize| {
                let tile = |number: usize| {
                    let far = shifted && frame == 4 && number < bad;
                    json!({"offset_px": [0.5, if far { 0.6 } else { 0.51 }]})
                };
                Value::from((0..8).map(tile).collect::<Vec<_>>())
            }
        };
        let mut case = renamed(
            Bench::new(),
            "denoise_align.tiles[].offset_px",
            "denoise_frame.tiles[].offset_px",
        );
        // Боевые ворота по сдвигу плиток в движении пусты: правило проверяется на доле неподвижной сцены.
        for rule in &mut case.tolerances.rules {
            if rule.field == "denoise_frame.tiles[].offset_px" {
                rule.allow = Allowance::FrameShare {
                    limit: 0.04,
                    share: 0.25,
                };
            }
        }
        case.phone = with_field("denoise_frame", "tiles", tiles(false));
        case.port = with_field("denoise_frame", "tiles", tiles(true));
        assert_eq!(system(&case.run(), "denoise").verdict, expected, "плиток {bad}");
    }
}

#[test]
fn a_frame_sum_forgives_moves_between_zones_and_not_a_changed_total() {
    let phone = json!({"n_eff_q2_sum": [500_000, 500_000]});
    let moved = judged_sums(phone.clone(), |_| json!({"n_eff_q2_sum": [400_000, 600_000]}));
    assert_eq!(moved.verdict, SystemVerdict::Matched, "{:?}", moved.fields);
    let changed = judged_sums(phone, |_| json!({"n_eff_q2_sum": [500_000, 513_000]}));
    assert_eq!(changed.verdict, SystemVerdict::Diverged);
}

#[test]
fn a_cell_count_is_judged_against_the_grid_of_the_denoiser() {
    // Сетка 10^6 ячеек, допуск 9,23e-3 — 9230 ячеек, какой бы ни была сама сумма.
    let phone = json!({"memory_cells": [1000]});
    let close = judged_sums(phone.clone(), |_| json!({"memory_cells": [10_230]}));
    assert_eq!(close.verdict, SystemVerdict::Matched, "{:?}", close.fields);
    let far = judged_sums(phone, |_| json!({"memory_cells": [10_231]}));
    assert_eq!(far.verdict, SystemVerdict::Diverged);
}

#[test]
fn a_rounding_tie_frame_allows_one_quantum_per_cell_and_no_other_frame_does() {
    // В фикстуре в памяти шумодава столько кадров, каков номер кадра: ничья — кадр 6.
    for (frame, expected) in [(6, SystemVerdict::Matched), (5, SystemVerdict::Diverged)] {
        let report = judged_sums(json!({"weight_q1023_sum": [8_520_000]}), move |number| {
            let extra = if number == frame { 900_000 } else { 0 };
            json!({"weight_q1023_sum": [8_520_000 + extra]})
        });
        assert_eq!(report.verdict, expected, "кадр {frame}: {:?}", report.fields);
    }
}

#[test]
fn a_reference_field_and_the_scene_measures_are_shown_and_do_not_gate() {
    let report = judged_sums(
        json!({"luma_change_q64_max": [3, 51], "n_eff_q2_sum": [1_000_000]}),
        |_| json!({"luma_change_q64_max": [3, 90], "n_eff_q2_sum": [1_000_100]}),
    );
    assert_eq!(report.verdict, SystemVerdict::Matched, "{:?}", report.fields);
    let line = |field: &str| {
        report
            .reference
            .iter()
            .find(|line| line.field == field)
            .unwrap_or_else(|| panic!("{:?}", report.reference))
    };
    assert!((line("shader_summary.zones.luma_change_q64_max").max_difference - 39.0).abs() < 1e-9);
    let relative = line("shader_summary.zones.n_eff_q2_sum")
        .scene_relative
        .expect("за сцену");
    assert!((relative - 100.0 / 1_000_100.0).abs() < 1e-12, "{relative}");
}
