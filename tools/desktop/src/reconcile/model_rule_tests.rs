//! Правило выбора модели шумодава и след разной модели: на тех же двух журналах, что и остальная сверка, с записями
//! `denoise_align` и сводками свёртки по времени.

use serde_json::{Value, json};

use super::*;

/// Сборка телефона из списка `phone_revisions` боевого файла допусков.
const BROKEN_REVISION: &str = "df13854d64c2-dirty";

const TEMPORAL: &str = "sums:denoise_temporal";

/// Что сторона записала о совмещении кадра: модель, F (`None` — F не считался) и `g` перспективной строки.
#[derive(Clone, Copy)]
struct Align {
    model: &'static str,
    f: Option<f64>,
    g: f64,
    keyframe: bool,
}

const AFFINE: Align = Align {
    model: "affine",
    f: Some(2.0),
    g: 0.0,
    keyframe: false,
};

fn perspective(f: f64, g: f64) -> Align {
    Align {
        model: "perspective",
        f: Some(f),
        g,
        keyframe: false,
    }
}

fn affine(f: f64) -> Align {
    Align { f: Some(f), ..AFFINE }
}

/// Дописывает в журнал стороны запись совмещения и сводку свёртки каждого кадра; `changed` — кадры, где число ячеек
/// полного доверия другое.
fn aligned(frames: [Align; FRAMES], changed: &'static [usize]) -> Change {
    Box::new(move |lines| {
        for (frame, align) in frames.iter().enumerate() {
            let step = line_of(lines, "video_step", frame).clone();
            let place = lines.iter().position(|line| *line == step).expect("шаг кадра");
            let cells = if changed.contains(&frame) { 500 } else { 900 };
            lines.insert(
                place + 1,
                json!({"k": "denoise_align", "sensor_ns": step["sensor_ns"], "n": step["n"], "t": step["t"],
                       "model": align.model, "model_f_ratio": align.f,
                       "model_rss_perspective": align.f.map(|_| 1.0),
                       "promoted_keyframe": align.keyframe, "inlier_tiles": 20,
                       "frame_to_anchor": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [align.g, 0.0, 1.0]]}),
            );
            lines.insert(
                place + 2,
                json!({"k": "shader_summary", "stage": "denoise_temporal", "sensor_ns": step["sensor_ns"],
                       "n": step["n"], "t": step["t"], "extent": [40, 25], "zones": {"full_trust_cells": [cells]}}),
            );
        }
    })
}

fn bench(phone: [Align; FRAMES], port: [Align; FRAMES]) -> Bench {
    bench_with(phone, port, &[])
}

/// То же, где у порта на кадрах `changed` другая сводка свёртки.
fn bench_with(phone: [Align; FRAMES], port: [Align; FRAMES], changed: &'static [usize]) -> Bench {
    let mut bench = Bench::new();
    // Телефон — сборка, у которой суммы остатков были неверны: иначе правило ничего не прощает.
    let aligned_phone = aligned(phone, &[]);
    bench.phone = Box::new(move |lines| {
        lines[0]["app"] = json!({"revision": BROKEN_REVISION});
        aligned_phone(lines);
    });
    bench.port = aligned(port, changed);
    let mut systems = FIXTURE_SYSTEMS.map(str::to_owned).to_vec();
    systems.push(TEMPORAL.to_owned());
    bench.selection = SystemSelection::Only(systems);
    bench
}

fn with(mut frames: [Align; FRAMES], changes: &[(usize, Align)]) -> [Align; FRAMES] {
    for (frame, align) in changes {
        frames[*frame] = *align;
    }
    frames
}

/// Спор у порога на кадре `frame`: телефон ниже порога, порт выше.
fn disputed(frame: usize, changed: &'static [usize]) -> Bench {
    bench_with(
        with([AFFINE; FRAMES], &[(frame, affine(9.0))]),
        with([AFFINE; FRAMES], &[(frame, perspective(11.0, 1e-6))]),
        changed,
    )
}

#[test]
fn a_large_f_with_an_affine_model_diverges_even_when_both_sides_agree() {
    let both = with([AFFINE; FRAMES], &[(4, affine(46.0))]);
    let comparison = bench(both, both).run();
    assert_eq!(comparison.model_rule.violations, vec![4]);
    let denoise = system(&comparison, "denoise");
    assert_eq!(
        (&denoise.verdict, denoise.first_diverged),
        (&SystemVerdict::Diverged, Some(4))
    );
    assert!(
        denoise.fields[0].allowed.contains("вопреки своему F"),
        "{:?}",
        denoise.fields
    );
}

#[test]
fn a_dispute_is_a_dispute_only_within_the_window_around_the_threshold() {
    for (phone_f, port_f, disputes, verdict) in [
        (6.5, 13.5, vec![6], SystemVerdict::Matched),
        (2.0, 11.0, vec![], SystemVerdict::Diverged),
        (9.0, 40.0, vec![], SystemVerdict::Diverged),
    ] {
        let comparison = bench(
            with([AFFINE; FRAMES], &[(6, affine(phone_f))]),
            with([AFFINE; FRAMES], &[(6, perspective(port_f, 1e-6))]),
        )
        .run();
        assert_eq!(comparison.model_rule.disputes, disputes, "F {phone_f} и {port_f}");
        assert_eq!(
            system(&comparison, "denoise").verdict,
            verdict,
            "F {phone_f} и {port_f}"
        );
    }
}

#[test]
fn the_difference_of_f_alone_is_shown_and_does_not_fail() {
    let comparison = bench(
        with([AFFINE; FRAMES], &[(4, affine(-3.0))]),
        with([AFFINE; FRAMES], &[(4, affine(6.0))]),
    )
    .run();
    let denoise = system(&comparison, "denoise");
    assert_eq!(denoise.verdict, SystemVerdict::Matched, "{:?}", denoise.fields);
    assert_eq!(comparison.model_rule.max_f_difference, Some(9.0));
    let line = denoise
        .reference
        .iter()
        .find(|line| line.field == "denoise_align.model_f_ratio")
        .expect("справочная строка F");
    assert!((line.max_difference - 9.0).abs() < 1e-9, "{line:?}");
}

#[test]
fn the_trace_of_a_dispute_outlives_the_keyframe_and_covers_the_memory_sums() {
    // Ключевой кадр сразу после спора; сводка свёртки порта расходится уже после него.
    let mut case = disputed(5, &[7]);
    let aligned_port = std::mem::replace(&mut case.port, unchanged());
    case.port = Box::new(move |lines| {
        aligned_port(lines);
        line_of(lines, "denoise_align", 6)["promoted_keyframe"] = json!(true);
    });
    let comparison = case.run();
    let rule = &comparison.model_rule;
    assert_eq!(rule.consequences.iter().copied().collect::<Vec<_>>(), vec![5, 6, 7]);
    let temporal = system(&comparison, TEMPORAL);
    assert_eq!(temporal.verdict, SystemVerdict::Matched, "{:?}", temporal.fields);
    let consequence = temporal.model_consequence.as_ref().expect("строка следствия");
    assert_eq!((consequence.frames, consequence.diverged_frames), (3, 1));
    assert_eq!(temporal.clean_frames, Some(CleanFrames { clean: 3, total: 6 }));
}

#[test]
fn a_restart_of_the_memory_on_both_sides_ends_the_trace() {
    let mut case = disputed(3, &[6]);
    for side in [&mut case.phone, &mut case.port] {
        let before = std::mem::replace(side, unchanged());
        *side = Box::new(move |lines| {
            before(lines);
            line_of(lines, "denoise_frame", 5)["outcome"] = json!("restarted");
        });
    }
    let comparison = case.run();
    assert_eq!(
        comparison.model_rule.consequences.iter().copied().collect::<Vec<_>>(),
        vec![3, 4]
    );
    let temporal = system(&comparison, TEMPORAL);
    assert_eq!(
        (&temporal.verdict, temporal.first_diverged),
        (&SystemVerdict::Diverged, Some(6))
    );
}

#[test]
fn less_than_half_of_clean_frames_cannot_be_matched() {
    let comparison = disputed(3, &[]).run();
    for name in ["denoise", TEMPORAL] {
        let report = system(&comparison, name);
        assert_eq!(report.clean_frames, Some(CleanFrames { clean: 1, total: 6 }), "{name}");
        assert!(
            matches!(&report.verdict, SystemVerdict::Partial { reason } if reason.contains("1 из 6")),
            "{name}: {:?}",
            report.verdict
        );
    }
    let (outcome, gaps) = judged(&disputed(3, &[]));
    assert_eq!(outcome, Outcome::Partial);
    assert!(names(&gaps).contains(&"denoise"), "{gaps:?}");
}

#[test]
fn a_dispute_inside_the_warm_up_leaves_no_clean_frames() {
    let comparison = disputed(1, &[]).run();
    let temporal = system(&comparison, TEMPORAL);
    assert_eq!(temporal.clean_frames, Some(CleanFrames { clean: 0, total: 6 }));
    assert!(
        matches!(temporal.verdict, SystemVerdict::Partial { .. }),
        "{:?}",
        temporal.verdict
    );
}

#[test]
fn without_f_a_different_model_stays_a_divergence_with_a_note() {
    let port = with([AFFINE; FRAMES], &[(3, perspective(10.5, 1e-6))]);
    let mut case = bench([AFFINE; FRAMES], port);
    // Прежняя сцена: у телефона полей выбора модели нет.
    let aligned_phone = std::mem::replace(&mut case.phone, unchanged());
    case.phone = Box::new(move |lines| {
        aligned_phone(lines);
        for line in lines.iter_mut().filter(|line| line["k"] == "denoise_align") {
            let record = line.as_object_mut().expect("запись");
            record.remove("model_f_ratio");
            record.remove("model_rss_perspective");
        }
    });
    let comparison = case.run();
    assert_eq!(comparison.model_rule.unverified, vec![3]);
    let denoise = system(&comparison, "denoise");
    assert_eq!(
        (&denoise.verdict, denoise.first_diverged),
        (&SystemVerdict::Diverged, Some(3))
    );
    assert!(
        denoise.notes.iter().any(|note| note.contains("не записан")),
        "{:?}",
        denoise.notes
    );
    assert!(
        denoise
            .fields
            .iter()
            .all(|field| !field.field.contains("model_f_ratio")),
        "{:?}",
        denoise.fields
    );
}

#[test]
fn the_threshold_of_each_side_comes_from_its_header_or_from_the_build() {
    let comparison = bench([AFFINE; FRAMES], [AFFINE; FRAMES]).run();
    let configured = camera_motion::MotionConfig::default()
        .image
        .perspective_significance_ratio;
    let port = comparison.model_rule.port_threshold;
    assert_eq!(
        (Value::from(port.value), port.from_header),
        (Value::from(configured), false)
    );

    // Телефон считал с порогом 5: его аффинная модель при F 7 — уже противоречие.
    let both = with([AFFINE; FRAMES], &[(4, affine(7.0))]);
    let mut case = bench(both, both);
    let aligned_phone = std::mem::replace(&mut case.phone, unchanged());
    case.phone = Box::new(move |lines| {
        lines[0]["settings"] = json!({"denoise_model_f_threshold": 5.0});
        aligned_phone(lines);
    });
    let comparison = case.run();
    assert!(comparison.model_rule.phone_threshold.from_header);
    assert_eq!(comparison.model_rule.violations, vec![4]);
}

/// Телефон остался на аффинной с F `phone_f`, порт выбрал гомографию по F выше порога. При 20 плитках F = −19 значит
/// «остаток гомографии в пять раз больше аффинного по модулю и отрицателен», F = −1 — обычную неудачную подгонку.
fn affine_against_perspective(phone_f: Option<f64>) -> Bench {
    bench(
        with([AFFINE; FRAMES], &[(6, Align { f: phone_f, ..AFFINE })]),
        with([AFFINE; FRAMES], &[(6, perspective(13.0, 1e-6))]),
    )
}

#[test]
fn a_broken_perspective_fit_of_the_phone_explains_its_different_model() {
    let comparison = affine_against_perspective(Some(-19.0)).run();
    assert_eq!(comparison.model_rule.broken_phone_fits.iter().collect::<Vec<_>>(), [&6]);
    let denoise = system(&comparison, "denoise");
    assert_eq!(denoise.verdict, SystemVerdict::Explained, "{denoise:?}");
    assert_eq!(denoise.explained[0].explained_by, "Выбор модели совмещения на телефоне");
}

#[test]
fn the_same_broken_fit_of_a_repaired_build_is_a_divergence() {
    for revision in [json!({"revision": "aa3774a6f00d"}), Value::Null] {
        let mut case = affine_against_perspective(Some(-19.0));
        let aligned_phone = std::mem::replace(&mut case.phone, unchanged());
        case.phone = Box::new(move |lines| {
            aligned_phone(lines);
            lines[0]["app"] = revision.clone();
        });
        let comparison = case.run();
        assert!(comparison.model_rule.broken_phone_fits.is_empty());
        assert_eq!(
            comparison.model_rule.unexplained_starts.iter().collect::<Vec<_>>(),
            [&6]
        );
        assert_eq!(system(&comparison, "denoise").verdict, SystemVerdict::Diverged);
    }
}

#[test]
fn an_ordinary_or_absent_f_of_the_phone_does_not_explain_a_different_model() {
    for phone_f in [Some(-1.0), None] {
        let comparison = affine_against_perspective(phone_f).run();
        assert!(comparison.model_rule.broken_phone_fits.is_empty(), "{phone_f:?}");
        assert_eq!(
            system(&comparison, "denoise").verdict,
            SystemVerdict::Diverged,
            "{phone_f:?}"
        );
    }
}

#[test]
fn an_impossible_f_on_the_side_of_the_port_is_not_forgiven() {
    let comparison = bench(
        with([AFFINE; FRAMES], &[(6, perspective(13.0, 1e-6))]),
        with([AFFINE; FRAMES], &[(6, affine(-19.0))]),
    )
    .run();
    assert!(comparison.model_rule.broken_phone_fits.is_empty());
    assert_eq!(system(&comparison, "denoise").verdict, SystemVerdict::Diverged);
}

/// Разная модель на кадре 4 с F телефона `phone_f`, у порта на кадрах `changed` другая сводка свёртки и на кадре 6
/// другой вердикт совмещения.
fn cascade_from_four(phone_f: f64) -> Bench {
    let mut case = bench_with(
        with([AFFINE; FRAMES], &[(4, affine(phone_f))]),
        with([AFFINE; FRAMES], &[(4, perspective(30.0, 1e-6))]),
        &[4, 6],
    );
    let aligned_port = std::mem::replace(&mut case.port, unchanged());
    case.port = Box::new(move |lines| {
        aligned_port(lines);
        line_of(lines, "denoise_align", 6)["status"] = json!("reset");
    });
    case
}

#[test]
fn everything_after_a_start_on_a_broken_fit_is_its_consequence() {
    let comparison = cascade_from_four(-16.0).run();
    let rule = &comparison.model_rule;
    assert_eq!(rule.broken_phone_fits.iter().collect::<Vec<_>>(), [&4]);
    assert!(rule.unexplained_starts.is_empty());
    for name in ["denoise", TEMPORAL] {
        let report = system(&comparison, name);
        assert_eq!(report.first_diverged, None, "{name}: {:?}", report.fields);
        assert!(!report.explained.is_empty(), "{name}");
        assert!(report.model_consequence.is_some(), "{name}");
    }
}

#[test]
fn a_start_without_a_broken_fit_stays_a_divergence_and_is_named() {
    let comparison = cascade_from_four(-1.0).run();
    assert_eq!(
        comparison.model_rule.unexplained_starts.iter().collect::<Vec<_>>(),
        [&4]
    );
    for name in ["denoise", TEMPORAL] {
        assert_eq!(system(&comparison, name).first_diverged, Some(4), "{name}");
    }
}

#[test]
fn a_negative_f_of_the_phone_alone_explains_nothing() {
    let both = [affine(-16.0); FRAMES];
    let comparison = bench_with(both, both, &[6]).run();
    assert!(comparison.model_rule.broken_phone_fits.is_empty());
    let temporal = system(&comparison, TEMPORAL);
    assert_eq!(
        (&temporal.verdict, temporal.first_diverged),
        (&SystemVerdict::Diverged, Some(6))
    );
}

/// Только телефон снял опору на кадре 6; F телефона на этом кадре — `phone_f`.
fn reset_only_on_the_phone(phone_f: f64) -> Comparison {
    let frames = with([AFFINE; FRAMES], &[(6, affine(phone_f))]);
    let mut case = bench(frames, frames);
    let aligned_phone = std::mem::replace(&mut case.phone, unchanged());
    case.phone = Box::new(move |lines| {
        aligned_phone(lines);
        let at = lines.len() - 1;
        lines.insert(
            at,
            json!({"k": "event", "event": "denoise_gpu_reset", "n": 900, "sensor_ns": scene_ns(6)}),
        );
    });
    case.run()
}

#[test]
fn a_different_reset_decision_starts_a_cascade_too() {
    let broken = reset_only_on_the_phone(-16.0);
    assert_eq!(system(&broken, "denoise").verdict, SystemVerdict::Explained);
    let sane = reset_only_on_the_phone(2.0);
    assert_eq!(system(&sane, "denoise").first_diverged, Some(6));
}
