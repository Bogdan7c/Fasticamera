//! Проверки сверки: два настоящих файла журналов (телефон и порт), пары кадров из строк проигрывателя, файл допусков
//! репозитория. Утверждается вердикт, кадр и поле — то, что читает человек.

use std::path::Path;

use serde_json::{Value, json};

use super::super::journal::{self, SideLog};
use super::super::tolerances::{Allowance, ClockField, Rule, TOLERANCES_FILE_NAME};
use super::super::versions::Numbers;
use super::*;
use crate::reconcile::completeness;
use crate::reconcile::references::{ReferencesReport, ReferencesVerdict};
use crate::reconcile::report::{CleanFrames, Gap, Outcome, SceneTail, Side};
use crate::reconcile::systems::{SystemSelection, all_systems};
use crate::test_dirs::ScratchDir;

const FRAMES: usize = 8;
/// Системы, записи которых есть в журналах фикстуры.
const FIXTURE_SYSTEMS: [&str; 5] = [
    "stabilization",
    "denoise",
    "white",
    "processing_params",
    "sums:denoise_hot",
];
/// Кадр, с которого кончается разгон.
const BOUNDARY: usize = 2;

fn scene_ns(frame: usize) -> i64 {
    1_000_000 + 100_000 * frame as i64
}

/// Часы прогона: сдвиг меняется посреди сцены, одной константой его не считать.
fn pc_ns(frame: usize) -> i64 {
    scene_ns(frame) + if frame < 4 { 50_000_000 } else { 90_000_000 }
}

/// Правка журнала порта или телефона перед записью в файл.
type Change = Box<dyn Fn(&mut Vec<Value>)>;

fn unchanged() -> Change {
    Box::new(|_| {})
}

/// Журнал стороны с часами `clock`: по кадру — приход, шаг видео, решение стабилизатора, шумодава, сводка.
fn journal_lines(clock: fn(usize) -> i64) -> Vec<Value> {
    let mut lines = vec![json!({
        "k": "header", "schema": 3, "layers": ["stabilization", "denoise", "white", "processing_zoom"]
    })];
    let mut n = 0;
    let mut push = |mut line: Value| {
        n += 1;
        line["n"] = json!(n);
        line["t"] = json!(n * 10);
        lines.push(line);
    };
    for frame in 0..FRAMES {
        let ns = clock(frame);
        push(json!({"k": "camera_frame", "seq": frame, "sensor_ns": ns}));
        if frame == 0 {
            push(json!({"k": "white_state", "cause": "layer_enabled", "held": {"kelvin": 5000.0}}));
            push(json!({"k": "processing_params", "sensor_ns": ns, "exposure_gain": 1.25, "changed": ["gain"]}));
        }
        push(json!({"k": "video_step", "sensor_ns": ns, "outcome": "submitted", "route": "direct", "cpu_ns": frame}));
        push(
            json!({"k": "stab_frame", "sensor_ns": ns, "seq": frame, "outcome": "ready",
                    "correction": [0.001 * frame as f64, 0.0, 0.0], "gap_from_ns": ns - 7, "edge_margin_px": 100.0}),
        );
        push(json!({"k": "answers_taken", "source": {"sensor_ns": ns}, "taken_on": {"sensor_ns": ns}}));
        push(json!({"k": "denoise_frame", "sensor_ns": ns, "outcome": "folded", "history": {"frames_held": frame}}));
        push(json!({"k": "shader_summary", "stage": "denoise_hot", "sensor_ns": ns,
                    "zones": {"hot_px": [3, 4], "level_q1023_sum": [1_000_000, 2_000_000]}}));
    }
    lines.push(json!({"k": "footer", "records_lost": 0}));
    lines
}

/// Строка вида `kind` на кадре (порядковый номер среди строк этого вида).
fn line_of<'lines>(lines: &'lines mut [Value], kind: &str, nth: usize) -> &'lines mut Value {
    lines
        .iter_mut()
        .filter(|line| line["k"] == kind)
        .nth(nth)
        .expect("строка есть")
}

fn stabilizer_version(number: u64) -> Numbers {
    Numbers::from([("stabilizer".to_owned(), number)])
}

struct Bench {
    phone: Change,
    port: Change,
    scene_versions: Numbers,
    tolerances: Tolerances,
    /// Метки кадров, которых в сцене нет.
    missing_from_scene: Vec<usize>,
    /// Кадры сцены, которых прогон порта не подал.
    missing_from_replay: Vec<usize>,
    /// Системы фикстуры названы явно: в её журналах есть записи только этих.
    selection: SystemSelection,
}

impl Bench {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("config")
            .join(TOLERANCES_FILE_NAME);
        Self {
            phone: unchanged(),
            port: unchanged(),
            scene_versions: stabilizer_version(1),
            tolerances: Tolerances::load(&path).expect("допуски репозитория"),
            missing_from_scene: Vec::new(),
            missing_from_replay: Vec::new(),
            selection: SystemSelection::Only(FIXTURE_SYSTEMS.map(str::to_owned).to_vec()),
        }
    }

    fn run(&self) -> Comparison {
        let scratch = ScratchDir::new("reconcile").expect("папка");
        let side = |name: &str, clock: fn(usize) -> i64, change: &Change| -> SideLog {
            let mut lines = journal_lines(clock);
            change(&mut lines);
            let path = scratch.path().join(name);
            let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
            std::fs::write(&path, text).expect("журнал записан");
            journal::read(&path).expect("журнал читается")
        };
        let phone = side("phone", scene_ns, &self.phone);
        let port = side("port", pc_ns, &self.port);
        let kept: Vec<usize> = (0..FRAMES)
            .filter(|frame| !self.missing_from_scene.contains(frame))
            .collect();
        let scene = SceneFrames {
            sensor_ns: kept.iter().map(|frame| scene_ns(*frame)).collect(),
            first_useful_frame: Some(BOUNDARY),
        };
        let mut replay = Replay::default();
        for frame in kept.iter().filter(|frame| !self.missing_from_replay.contains(frame)) {
            replay.take(
                &json!({"kind": "frame", "scene": "s", "scene_stream": "main", "outcome": "delivered",
                                "scene_ns": scene_ns(*frame), "pc_ns": pc_ns(*frame)}),
            );
        }
        compare(
            &CompareInput {
                scene: &scene,
                replay: &replay,
                phone: &phone,
                port: &port,
                scene_versions: &self.scene_versions,
                build_versions: &stabilizer_version(1),
                selection: &self.selection,
            },
            &self.tolerances,
        )
    }
}

/// Общий исход и пропуски — как их выносит сверка; эталонов в этой фикстуре нет.
fn judged(bench: &Bench) -> (Outcome, Vec<Gap>) {
    let comparison = bench.run();
    let references = ReferencesReport {
        verdict: ReferencesVerdict::NothingToCompare {
            reason: "эталонов нет".to_owned(),
        },
        compared: 0,
        diverged: 0,
        port_missing: 0,
        phone_skipped: 0,
        model_consequences: 0,
        worst: None,
        frames: Vec::new(),
    };
    let gaps = completeness::gaps(&comparison, &bench.tolerances.required_systems, &references);
    (Outcome::of(&comparison.systems, &references.verdict, &gaps), gaps)
}

fn outcome(bench: &Bench) -> Outcome {
    judged(bench).0
}

/// Что называет перечень пропусков.
fn names(gaps: &[Gap]) -> Vec<&str> {
    gaps.iter().map(|gap| gap.what.as_str()).collect()
}

fn system<'report>(comparison: &'report Comparison, name: &str) -> &'report SystemReport {
    comparison
        .systems
        .iter()
        .find(|system| system.system == name)
        .expect("система есть в отчёте")
}

/// Подложенная поправка стабилизатора порта на кадре `frame`.
fn skew_correction(frame: usize, by: f64) -> Change {
    Box::new(move |lines| {
        let value = &mut line_of(lines, "stab_frame", frame)["correction"][1];
        *value = json!(value.as_f64().expect("число") + by);
    })
}

#[test]
fn a_run_against_itself_has_no_differences() {
    let bench = Bench::new();
    let comparison = bench.run();
    for name in [
        "tempo",
        "stabilization",
        "denoise",
        "white",
        "processing_params",
        "sums:denoise_hot",
    ] {
        let report = system(&comparison, name);
        assert_eq!(report.verdict, SystemVerdict::Matched, "{name}: {report:?}");
        assert_eq!(
            (report.diverged_frames, report.warm_up_diverged_frames),
            (0, 0),
            "{name}"
        );
        assert_eq!(
            (report.frames_compared, report.converged_from),
            (FRAMES, Some(0)),
            "{name}"
        );
    }
    assert_eq!(outcome(&bench), Outcome::Matched);
}

#[test]
fn an_injected_difference_names_system_frame_and_field() {
    let mut bench = Bench::new();
    bench.port = skew_correction(5, 0.25);
    let comparison = bench.run();
    let report = system(&comparison, "stabilization");
    assert_eq!(report.verdict, SystemVerdict::Diverged);
    assert_eq!((report.first_diverged, report.diverged_frames), (Some(5), 1));
    assert_eq!(report.converged_from, Some(6), "после кадра 5 снова всё в допуске");
    let field = &report.fields[0];
    assert_eq!(field.field, "stab_frame.correction[1]");
    assert_eq!((field.phone.as_f64(), field.port.as_f64()), (Some(0.0), Some(0.25)));
    assert_eq!(system(&comparison, "denoise").verdict, SystemVerdict::Matched);
    assert_eq!(outcome(&bench).exit_code(), 1);
}

#[test]
fn a_clock_field_is_compared_in_scene_time() {
    // Метка на 3 нс в часах прогона другая: перевод в часы сцены обязан это увидеть, а не скрыть.
    let mut bench = Bench::new();
    bench.port = Box::new(|lines| {
        let value = &mut line_of(lines, "stab_frame", 6)["gap_from_ns"];
        *value = json!(value.as_i64().expect("метка") + 3);
    });
    let report = bench.run();
    let field = &system(&report, "stabilization").fields[0];
    assert_eq!(field.field, "stab_frame.gap_from_ns");
    assert_eq!(
        (field.phone.as_i64(), field.port.as_i64()),
        (Some(scene_ns(6) - 7), Some(scene_ns(6) - 4))
    );
}

/// Кадр 5 (новый отрезок) ссылается на кадр 3 (старый): метка кадра переводится по своей паре, а не сдвигом кадра 5.
#[test]
fn a_reference_to_a_frame_of_an_earlier_leg_keeps_its_own_clock_offset() {
    let refer = |clock: fn(usize) -> i64| -> Change {
        Box::new(move |lines| {
            line_of(lines, "stab_frame", 5)["gap_to_ns"] = json!(clock(3));
        })
    };
    let mut bench = Bench::new();
    bench.tolerances.scene_clock.push(ClockField {
        field: "stab_frame.gap_to_ns".to_owned(),
        reason: "проверка".to_owned(),
    });
    bench.phone = refer(scene_ns);
    bench.port = refer(pc_ns);
    assert_eq!(system(&bench.run(), "stabilization").verdict, SystemVerdict::Matched);
}

#[test]
fn warm_up_difference_is_not_a_defect_and_convergence_frame_is_named() {
    let mut bench = Bench::new();
    bench.port = skew_correction(1, 0.5);
    let comparison = bench.run();
    let report = system(&comparison, "stabilization");
    assert_eq!(report.verdict, SystemVerdict::Matched);
    assert_eq!((report.warm_up_diverged_frames, report.diverged_frames), (1, 0));
    assert_eq!(report.converged_from, Some(2));

    let mut bench = Bench::new();
    bench.port = skew_correction(7, 0.5);
    let comparison = bench.run();
    assert_eq!(
        system(&comparison, "stabilization").converged_from,
        None,
        "разошлась на последнем кадре: не сошлась"
    );
}

#[test]
fn another_algorithm_version_is_refused_and_a_missing_one_is_named() {
    let mut bench = Bench::new();
    bench.scene_versions = stabilizer_version(7);
    let comparison = bench.run();
    let report = system(&comparison, "stabilization");
    let SystemVerdict::Incomparable {
        from_frame: None,
        reason,
    } = &report.verdict
    else {
        panic!("ждали отказ: {report:?}");
    };
    assert!(reason.contains("версии 7") && reason.contains("версия 1"), "{reason}");
    assert_eq!(report.frames_compared, 0, "ложного расхождения не выдаём");
    assert_eq!(outcome(&bench).exit_code(), 2);

    let mut bench = Bench::new();
    bench.scene_versions = Numbers::new();
    let comparison = bench.run();
    let report = system(&comparison, "stabilization");
    assert_eq!(report.verdict, SystemVerdict::Matched);
    assert!(
        report.notes.iter().any(|note| note.contains("неизвестна")),
        "{report:?}"
    );
}

/// Телефон обработал кадр 5 с другой поправкой, чем порт, а сцены с этим кадром нет.
#[test]
fn a_recorder_hole_makes_the_rest_incomparable() {
    let mut bench = Bench::new();
    bench.missing_from_scene = vec![5];
    bench.port = skew_correction(6, 0.5);
    let comparison = bench.run();
    assert_eq!(
        comparison.recorder_hole_from,
        Some(5),
        "пятый по счёту кадр сцены — это кадр 6"
    );
    let report = system(&comparison, "stabilization");
    assert!(
        matches!(
            report.verdict,
            SystemVerdict::Incomparable {
                from_frame: Some(5),
                ..
            }
        ),
        "{report:?}"
    );
    assert_eq!((report.diverged_frames, report.frames_compared), (0, 5));
}

#[test]
fn a_frame_lost_by_the_camera_keeps_the_whole_scene_comparable() {
    let mut bench = Bench::new();
    bench.missing_from_scene = vec![5];
    // Камера кадр не отдала: у телефона на нём нет ни шага, ни решений.
    bench.phone = Box::new(|lines| lines.retain(|line| line["sensor_ns"] != scene_ns(5)));
    let comparison = bench.run();
    assert_eq!(comparison.recorder_hole_from, None);
    let report = system(&comparison, "stabilization");
    assert_eq!(report.verdict, SystemVerdict::Matched);
    assert_eq!(report.frames_compared, FRAMES - 1);
}

#[test]
fn a_frame_processed_by_one_side_is_named_by_tempo_only() {
    let mut bench = Bench::new();
    bench.phone = Box::new(|lines| {
        lines.retain(|line| {
            let decision = matches!(line["k"].as_str(), Some("video_step" | "stab_frame" | "denoise_frame"));
            !(decision && line["sensor_ns"] == scene_ns(4))
        });
    });
    let comparison = bench.run();
    let tempo = system(&comparison, "tempo");
    assert_eq!(
        (&tempo.verdict, tempo.first_diverged),
        (&SystemVerdict::Diverged, Some(4))
    );
    assert_eq!(system(&comparison, "stabilization").verdict, SystemVerdict::Matched);
}

#[test]
fn a_layer_switched_off_on_the_phone_is_nothing_to_compare() {
    let mut bench = Bench::new();
    bench.phone = Box::new(|lines| {
        lines[0]["layers"] = json!(["denoise"]);
        lines.retain(|line| line["k"] != "stab_frame");
    });
    let comparison = bench.run();
    assert!(
        matches!(&system(&comparison, "stabilization").verdict,
                 SystemVerdict::NothingToCompare { reason, .. } if reason.contains("выключен")),
        "{:?}",
        system(&comparison, "stabilization")
    );
}

#[test]
fn a_relaxed_tolerance_changes_the_verdict_and_counters_stay_exact() {
    let skew: fn() -> Change = || {
        Box::new(|lines| {
            line_of(lines, "shader_summary", 6)["zones"]["level_q1023_sum"][0] = json!(1_000_010);
        })
    };
    let mut bench = Bench::new();
    bench.port = skew();
    // 10 на 3 миллиона — больше допуска 2,71e-6 доли.
    assert_eq!(
        system(&bench.run(), "sums:denoise_hot").verdict,
        SystemVerdict::Diverged
    );
    bench.tolerances.rules.insert(
        0,
        Rule {
            field: "shader_summary.zones.level_q1023_sum".to_owned(),
            allow: Allowance::FrameSum {
                relative: 1e-5,
                rounding_tie_at: None,
            },
            reason: "проверка".to_owned(),
            when: None,
            explained_by: None,
        },
    );
    assert_eq!(system(&bench.run(), "sums:denoise_hot").verdict, SystemVerdict::Matched);
    bench.port = Box::new(|lines| line_of(lines, "shader_summary", 6)["zones"]["hot_px"][1] = json!(5));
    assert_eq!(
        system(&bench.run(), "sums:denoise_hot").verdict,
        SystemVerdict::Diverged
    );
}

#[test]
fn an_explained_difference_is_shown_and_does_not_fail() {
    let mut bench = Bench::new();
    bench.port = skew_correction(5, 0.25);
    bench.tolerances.rules.insert(
        0,
        Rule {
            field: "stab_frame.correction[]".to_owned(),
            allow: Allowance::Exact,
            reason: "проверка".to_owned(),
            when: None,
            explained_by: Some("математика ARM и x86".to_owned()),
        },
    );
    let comparison = bench.run();
    let report = system(&comparison, "stabilization");
    assert_eq!(report.verdict, SystemVerdict::Explained);
    assert_eq!(
        (report.explained[0].explained_by.as_str(), report.explained[0].frames),
        ("математика ARM и x86", 1)
    );
    assert_eq!(outcome(&bench), Outcome::Matched);
}

#[test]
fn values_written_only_on_change_are_compared_as_effective_on_each_frame() {
    // Порт переписал те же параметры на кадре 4 — действующее значение то же.
    let repeat_on_four = |gain: f64| -> Change {
        Box::new(move |lines| {
            lines.retain(|line| line["k"] != "answers_taken");
            let at = lines.len() - 1;
            lines.insert(
                at,
                json!({"k": "processing_params", "n": 900, "sensor_ns": pc_ns(4), "exposure_gain": gain,
                       "changed": []}),
            );
        })
    };
    let mut bench = Bench::new();
    bench.port = repeat_on_four(1.25);
    assert_eq!(
        system(&bench.run(), "processing_params").verdict,
        SystemVerdict::Matched
    );
    bench.port = repeat_on_four(2.0);
    let comparison = bench.run();
    let report = system(&comparison, "processing_params");
    assert_eq!((report.first_diverged, report.diverged_frames), (Some(4), FRAMES - 4));
}

#[test]
fn a_state_without_frame_key_is_placed_by_order_and_says_so() {
    let mut bench = Bench::new();
    bench.port = Box::new(|lines| {
        let frame_five = lines
            .iter()
            .position(|line| line["k"] == "camera_frame" && line["seq"] == 5)
            .expect("кадр 5");
        let n = lines[frame_five]["n"].as_u64().expect("номер");
        lines.insert(
            frame_five + 1,
            json!({"k": "white_state", "n": n, "cause": "followed", "held": {"kelvin": 6000.0}}),
        );
    });
    let comparison = bench.run();
    let report = system(&comparison, "white");
    assert_eq!((report.first_diverged, report.diverged_frames), (Some(5), FRAMES - 5));
    assert!(
        report.notes.iter().any(|note| note.contains("по порядку")),
        "{report:?}"
    );
}

#[test]
fn answer_delay_is_compared_in_frames() {
    let answers = |clock: fn(usize) -> i64, delay: usize| -> Change {
        Box::new(move |lines| {
            let at = lines.len() - 1;
            lines.insert(
                at,
                json!({"k": "answers_taken", "n": 901, "source": {"sensor_ns": clock(3)},
                       "taken_on": {"sensor_ns": clock(3 + delay)}}),
            );
        })
    };
    let mut bench = Bench::new();
    bench.phone = answers(scene_ns, 2);
    bench.port = answers(pc_ns, 2);
    assert_eq!(system(&bench.run(), "tempo").verdict, SystemVerdict::Matched);
    bench.port = answers(pc_ns, 1);
    let comparison = bench.run();
    let field = &system(&comparison, "tempo").fields[0];
    assert_eq!(field.field, "answers_taken.lag_frames");
    assert_eq!((field.phone.as_i64(), field.port.as_i64()), (Some(2), Some(1)));
}

/// Журналы только с темпом: все слои выключены и у телефона, и у порта.
fn layers_off() -> Change {
    Box::new(|lines| {
        lines[0]["layers"] = json!([]);
        lines.retain(|line| {
            ["header", "footer", "camera_frame", "video_step", "answers_taken"]
                .iter()
                .any(|kind| line["k"] == *kind)
        });
    })
}

#[test]
fn a_run_shorter_than_the_scene_is_partial_and_names_the_first_missing_frame() {
    let mut bench = Bench::new();
    bench.missing_from_replay = vec![5, 6, 7];
    let (outcome, gaps) = judged(&bench);
    assert_eq!((outcome, outcome.exit_code()), (Outcome::Partial, 2), "{gaps:?}");
    assert_eq!(names(&gaps), ["кадры сцены"]);
    assert_eq!(
        (gaps[0].count, gaps[0].first_frame, gaps[0].side),
        (3, Some(5), Side::Port)
    );
}

#[test]
fn frames_missing_only_inside_the_warm_up_do_not_spoil_the_verdict() {
    let mut bench = Bench::new();
    bench.missing_from_replay = vec![0];
    assert_eq!(judged(&bench), (Outcome::Matched, Vec::new()));
}

#[test]
fn a_difference_outweighs_an_incomplete_comparison() {
    let mut bench = Bench::new();
    bench.missing_from_replay = vec![7];
    bench.port = skew_correction(4, 0.25);
    let (outcome, gaps) = judged(&bench);
    assert_eq!((outcome, outcome.exit_code()), (Outcome::Diverged, 1));
    assert_eq!(names(&gaps), ["кадры сцены"], "пропуски перечислены и при расхождении");
}

#[test]
fn every_required_system_without_records_gets_a_row_and_makes_the_total_partial() {
    let mut bench = Bench::new();
    bench.selection = SystemSelection::All;
    bench.phone = layers_off();
    bench.port = layers_off();
    let comparison = bench.run();
    assert_eq!(system(&comparison, "tempo").verdict, SystemVerdict::Matched);
    let required = &bench.tolerances.required_systems;
    for name in required.iter().filter(|name| *name != "tempo") {
        let verdict = &system(&comparison, name).verdict;
        assert!(
            matches!(
                verdict,
                SystemVerdict::NothingToCompare {
                    lacking: Side::Both,
                    ..
                }
            ),
            "{name}: {verdict:?}"
        );
    }
    let (outcome, gaps) = judged(&bench);
    assert_eq!((outcome, outcome.exit_code()), (Outcome::Partial, 2));
    assert_eq!(gaps.len(), required.len() - 1, "{gaps:?}");
}

#[test]
fn narrowing_by_name_keeps_tempo_and_makes_the_rest_deliberately_absent() {
    let mut bench = Bench::new();
    bench.selection = SystemSelection::Only(vec!["denoise".to_owned()]);
    let comparison = bench.run();
    let compared: Vec<&str> = comparison.systems.iter().map(|system| system.system.as_str()).collect();
    assert_eq!(compared, ["tempo", "denoise"]);
    assert_eq!(judged(&bench), (Outcome::Matched, Vec::new()));
    let required = &bench.tolerances.required_systems;
    let excluded = bench.selection.excluded(required);
    assert_eq!(excluded.len(), required.len() - 2);
    assert!(excluded.iter().any(|name| name == "stabilization"));
}

#[test]
fn a_layer_off_on_one_side_names_that_side() {
    let mut bench = Bench::new();
    bench.port = Box::new(|lines| lines[0]["layers"] = json!(["stabilization", "denoise", "processing_zoom"]));
    let (outcome, gaps) = judged(&bench);
    assert_eq!(outcome, Outcome::Partial);
    assert_eq!(names(&gaps), ["white"]);
    assert_eq!(gaps[0].side, Side::Port);
}

#[test]
fn every_required_name_of_the_shipped_file_is_a_system_the_comparison_builds() {
    let empty = ScratchDir::new("reconcile-empty").expect("папка");
    let path = empty.path().join("journal");
    std::fs::write(&path, "{\"k\":\"header\",\"schema\":3}\n").expect("журнал записан");
    let log = journal::read(&path).expect("журнал читается");
    let required = Bench::new().tolerances.required_systems;
    let built = all_systems(&log, &log, &required, &SystemSelection::All);
    let built: Vec<&str> = built.iter().map(|system| system.name.as_str()).collect();
    let mut wanted: Vec<&str> = required.iter().map(String::as_str).collect();
    let mut sorted = built.clone();
    wanted.sort_unstable();
    sorted.sort_unstable();
    assert_eq!(
        sorted, wanted,
        "опечатка в списке или новая постоянная система без записи в нём"
    );
    let misspelled = SystemSelection::Only(vec!["whtie".to_owned()]);
    assert_eq!(misspelled.unknown_name(&required), Some("whtie"));
}

/// Добавляет в журнал стадии пространственной чистки строку `line` перед `footer`.
fn with_line(line: Value) -> Change {
    Box::new(move |lines| {
        let at = lines.len() - 1;
        let mut line = line.clone();
        line["n"] = json!(900);
        lines.insert(at, line);
    })
}

/// Вердикт стадии `denoise_spatial`, которой фикстура не пишет, и общий исход.
fn spatial(bench: &mut Bench) -> (SystemVerdict, Outcome, Vec<Gap>) {
    bench.selection = SystemSelection::Only(vec!["sums:denoise_spatial".to_owned()]);
    let verdict = system(&bench.run(), "sums:denoise_spatial").verdict.clone();
    let (outcome, gaps) = judged(bench);
    (verdict, outcome, gaps)
}

#[test]
fn a_stage_nobody_ran_with_the_layer_on_is_not_a_gap() {
    let (verdict, outcome, gaps) = spatial(&mut Bench::new());
    assert_eq!(verdict, SystemVerdict::NotRun);
    assert_eq!((outcome, gaps), (Outcome::Matched, Vec::new()));
}

#[test]
fn a_stage_nobody_ran_with_the_layer_off_or_unknown_stays_a_gap() {
    for layers in [
        json!({"k": "header", "schema": 3, "layers": []}),
        json!({"k": "header", "schema": 3}),
    ] {
        let mut bench = Bench::new();
        bench.port = Box::new(move |lines| lines[0] = layers.clone());
        let (verdict, outcome, gaps) = spatial(&mut bench);
        assert!(
            matches!(
                verdict,
                SystemVerdict::NothingToCompare {
                    lacking: Side::Port,
                    ..
                }
            ),
            "{verdict:?}"
        );
        assert_eq!(outcome, Outcome::Partial);
        assert!(names(&gaps).contains(&"sums:denoise_spatial"), "{gaps:?}");
    }
}

#[test]
fn a_stage_written_by_one_side_only_is_a_difference() {
    let summary = |clock: fn(usize) -> i64| {
        with_line(json!({"k": "shader_summary", "stage": "denoise_spatial", "sensor_ns": clock(3), "zones": {}}))
    };
    for phone_writes in [true, false] {
        let mut bench = Bench::new();
        if phone_writes {
            bench.phone = summary(scene_ns);
        } else {
            bench.port = summary(pc_ns);
        }
        let (verdict, outcome, _) = spatial(&mut bench);
        assert_eq!(verdict, SystemVerdict::Diverged, "пишет телефон: {phone_writes}");
        assert_eq!(outcome, Outcome::Diverged);
    }
}

#[test]
fn a_failed_summary_is_not_a_stage_that_did_not_run() {
    let failed = || {
        with_line(json!({"k": "event", "event": "shader_summary_unavailable",
                         "stage": "denoise_spatial", "reason": "build_failed"}))
    };
    let mut bench = Bench::new();
    bench.phone = failed();
    let (verdict, outcome, gaps) = spatial(&mut bench);
    let SystemVerdict::NothingToCompare { lacking, reason } = verdict else {
        panic!("{verdict:?}");
    };
    assert_eq!(lacking, Side::Phone);
    assert!(reason.contains("build_failed"), "{reason}");
    assert_eq!(outcome, Outcome::Partial);
    assert!(gaps.iter().any(|gap| gap.reason.contains("build_failed")), "{gaps:?}");
}

#[test]
fn a_stage_that_failed_midway_on_both_sides_is_not_matched() {
    let failed_midway = |clock: fn(usize) -> i64| -> Change {
        Box::new(move |lines| {
            let at = lines.len() - 1;
            lines.insert(
                at,
                json!({"k": "shader_summary", "n": 900, "stage": "denoise_spatial",
                                    "sensor_ns": clock(3), "zones": {}}),
            );
            lines.insert(
                at + 1,
                json!({"k": "event", "n": 901, "event": "shader_summary_unavailable",
                                        "stage": "denoise_spatial", "reason": "read_failed"}),
            );
        })
    };
    let mut bench = Bench::new();
    bench.phone = failed_midway(scene_ns);
    bench.port = failed_midway(pc_ns);
    let (verdict, outcome, _) = spatial(&mut bench);
    assert!(matches!(verdict, SystemVerdict::Incomparable { .. }), "{verdict:?}");
    assert_eq!(outcome, Outcome::Partial);
}

#[test]
fn no_answer_records_on_either_side_leaves_the_delay_unverified() {
    let without = || -> Change { Box::new(|lines| lines.retain(|line| line["k"] != "answers_taken")) };
    // Записи порта без пары у телефона не сравниваются, а записи телефона без пары у порта — уже расхождение.
    for (phone, port, side, expected) in [
        (true, false, Side::Phone, Outcome::Partial),
        (false, true, Side::Port, Outcome::Diverged),
        (true, true, Side::Both, Outcome::Partial),
    ] {
        let mut bench = Bench::new();
        if phone {
            bench.phone = without();
        }
        if port {
            bench.port = without();
        }
        let (outcome, gaps) = judged(&bench);
        let gap = gaps
            .iter()
            .find(|gap| gap.what == "опоздание ответов видеокарты")
            .unwrap_or_else(|| panic!("{gaps:?}"));
        assert_eq!((gap.side, outcome), (side, expected));
    }
}

#[path = "tail_tests.rs"]
mod tail;

#[path = "model_rule_tests.rs"]
mod model;

#[path = "aggregate_tests.rs"]
mod aggregate;

#[path = "request_tests.rs"]
mod request;
