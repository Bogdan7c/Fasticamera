//! Хвост сцены: что порту взять неоткуда, а что остаётся расхождением.

use super::*;

/// «Взгляд вперёд» фикстуры: шагу кадра нужны ещё два кадра.
const LOOK_AHEAD: usize = 2;
/// Последний кадр сцены фикстуры.
const LAST: usize = FRAMES - 1;
/// Записи шага кадра.
const STEP_KINDS: [&str; 4] = ["video_step", "stab_frame", "denoise_frame", "shader_summary"];

/// Дополняет журнал стороны: кольцо из трёх слотов, «взгляд вперёд» и ответ, учтённый на следующем кадре.
fn paced(clock: fn(usize) -> i64, look_ahead: usize) -> Change {
    Box::new(move |lines| {
        lines.retain(|line| line["k"] != "answers_taken");
        let steps: Vec<usize> = (0..lines.len()).filter(|&at| lines[at]["k"] == "video_step").collect();
        for at in steps {
            let ns = lines[at]["sensor_ns"].clone();
            let Some(frame) = (0..FRAMES).find(|&frame| ns == json!(clock(frame))) else {
                continue;
            };
            lines[at]["slot"] = json!(frame % 3);
        }
        for frame in 0..FRAMES {
            if let Some(line) = lines
                .iter_mut()
                .find(|line| line["k"] == "stab_frame" && line["sensor_ns"] == json!(clock(frame)))
            {
                line["look_ahead"] = json!({"future_frames": look_ahead});
            }
            let at = lines.len() - 1;
            lines.insert(
                at,
                json!({"k": "answers_taken", "n": 1000 + frame, "source": {"sensor_ns": clock(frame)},
                       "taken_on": {"sensor_ns": clock(frame + 1)}}),
            );
        }
    })
}

/// Телефон: после конца сцены камера отдала ещё кадр, и только после него появились шаги кадров с `steps_from` и
/// ответы кадров с `answers_from`.
fn phone_after_the_end(look_ahead: usize, steps_from: usize, answers_from: usize) -> Change {
    Box::new(move |lines| {
        paced(scene_ns, look_ahead)(lines);
        let late = |frames_from: usize, ns: &Value| (frames_from..FRAMES).any(|frame| *ns == json!(scene_ns(frame)));
        let mut order = 2000;
        for line in lines.iter_mut() {
            let step = line["k"] == "video_step" && late(steps_from, &line["sensor_ns"]);
            let answer = line["k"] == "answers_taken" && late(answers_from, &line["source"]["sensor_ns"]);
            if step || answer {
                order += 1;
                line["n"] = json!(order);
            }
        }
        let at = lines.len() - 1;
        lines.insert(
            at,
            json!({"k": "camera_frame", "n": 2000, "seq": FRAMES, "sensor_ns": scene_ns(FRAMES)}),
        );
    })
}

/// У порта нет записей шага кадров `steps` и ответов кадров `answers`.
fn port_without(steps: Vec<usize>, answers: Vec<usize>, look_ahead: usize) -> Change {
    Box::new(move |lines| {
        paced(pc_ns, look_ahead)(lines);
        lines.retain(|line| {
            let gone = |frames: &[usize], ns: &Value| frames.iter().any(|&frame| *ns == json!(pc_ns(frame)));
            let step = STEP_KINDS.iter().any(|kind| line["k"] == *kind) && gone(&steps, &line["sensor_ns"]);
            let answer = line["k"] == "answers_taken" && gone(&answers, &line["source"]["sensor_ns"]);
            !step && !answer
        });
    })
}

fn bench(phone: Change, port: Change) -> Bench {
    let mut bench = Bench::new();
    bench.phone = phone;
    bench.port = port;
    bench
}

fn tempo_of(bench: &Bench) -> SystemReport {
    system(&bench.run(), "tempo").clone()
}

#[test]
fn records_that_need_frames_after_the_scene_are_a_tail_not_a_difference() {
    let bench = bench(
        phone_after_the_end(LOOK_AHEAD, 6, 5),
        port_without(vec![6, 7], vec![5, 6, 7], LOOK_AHEAD),
    );
    let comparison = bench.run();
    assert_eq!(system(&comparison, "tempo").verdict, SystemVerdict::Matched);
    assert_eq!(judged(&bench), (Outcome::Matched, Vec::new()));
    assert_eq!(
        comparison.scene_tail,
        Some(SceneTail {
            first_frame: 5,
            frames: 3
        })
    );
}

/// Перегруженный телефон: кадры потеряны очередью прямо в хвосте, поэтому в номерах кадров хвост длиннее, чем
/// кольцо слотов, а в обработанных кадрах — в его пределах.
#[test]
fn a_tail_with_dropped_frames_is_counted_in_processed_frames() {
    // Обе стороны не обработали кадры 4 и 5. После кадра 2 в номерах идут пять кадров, обработанных — три (3, 6, 7)
    // при глубине три (кольцо; «взгляда вперёд» нет).
    let dropped = |clock: fn(usize) -> i64, change: Change| -> Change {
        Box::new(move |lines| {
            change(lines);
            lines.retain(|line| {
                let ns = [json!(clock(4)), json!(clock(5))];
                let step = STEP_KINDS.iter().any(|kind| line["k"] == *kind) && ns.contains(&line["sensor_ns"]);
                let answer = line["k"] == "answers_taken" && ns.contains(&line["source"]["sensor_ns"]);
                !step && !answer
            });
        })
    };
    let bench = bench(
        dropped(scene_ns, phone_after_the_end(0, 3, 2)),
        dropped(pc_ns, port_without(vec![3, 6, 7], vec![2, 3, 6, 7], 0)),
    );
    let comparison = bench.run();
    let tempo = system(&comparison, "tempo");
    assert_eq!(tempo.verdict, SystemVerdict::Matched, "{tempo:?}");
    assert_eq!(
        comparison.scene_tail,
        Some(SceneTail {
            first_frame: 2,
            frames: 4
        })
    );
}

#[test]
fn a_tail_longer_than_look_ahead_and_the_slot_ring_is_a_difference() {
    // Телефон будто бы всё сделал после конца сцены: прощаются только последние кадры (глубина — кольцо из трёх).
    let all: Vec<usize> = (0..=LAST).collect();
    let bench = bench(phone_after_the_end(0, 0, 0), port_without(all.clone(), all, 0));
    assert_eq!(tempo_of(&bench).first_diverged, Some(BOUNDARY));
}

#[test]
fn a_run_cut_short_is_not_covered_by_the_tail() {
    let cut: Vec<usize> = (3..=LAST).collect();
    let bench = bench(
        phone_after_the_end(LOOK_AHEAD, 6, 5),
        port_without(cut.clone(), cut, LOOK_AHEAD),
    );
    let tempo = tempo_of(&bench);
    assert_eq!(tempo.verdict, SystemVerdict::Diverged);
    assert_eq!(tempo.first_diverged, Some(3), "{tempo:?}");
    assert_eq!(outcome(&bench), Outcome::Diverged);
}

#[test]
fn a_hole_before_the_last_step_of_the_port_is_a_difference() {
    let bench = bench(
        phone_after_the_end(LOOK_AHEAD, 6, 5),
        port_without(vec![6], Vec::new(), LOOK_AHEAD),
    );
    assert_eq!(tempo_of(&bench).first_diverged, Some(6));
}

#[test]
fn without_a_camera_frame_after_the_scene_nothing_is_excused() {
    let bench = bench(
        paced(scene_ns, LOOK_AHEAD),
        port_without(vec![7], Vec::new(), LOOK_AHEAD),
    );
    let comparison = bench.run();
    assert_eq!(system(&comparison, "tempo").first_diverged, Some(7));
    assert_eq!(comparison.scene_tail, None);
}

/// Журнал телефона закрылся раньше: нет записей `kinds` на кадрах `frames`.
fn phone_without(kinds: &'static [&'static str], frames: Vec<usize>) -> Change {
    Box::new(move |lines| {
        paced(scene_ns, LOOK_AHEAD)(lines);
        lines.retain(|line| {
            let ns = if line["k"] == "answers_taken" {
                &line["source"]["sensor_ns"]
            } else {
                &line["sensor_ns"]
            };
            !(kinds.iter().any(|kind| line["k"] == *kind) && frames.iter().any(|&frame| *ns == json!(scene_ns(frame))))
        });
    })
}

#[test]
fn records_the_phone_journal_closed_before_are_a_tail_not_a_difference() {
    // Шаги кадров 7 телефон не записал вовсе, ответы и сводки — с кадра 5: их забрал бы следующий шаг.
    let phone: Change = Box::new(|lines| {
        phone_without(&["answers_taken", "shader_summary"], vec![5, 6, 7])(lines);
        lines.retain(|line| {
            !(STEP_KINDS.iter().any(|kind| line["k"] == *kind) && line["sensor_ns"] == json!(scene_ns(LAST)))
        });
    });
    let bench = bench(phone, paced(pc_ns, LOOK_AHEAD));
    let comparison = bench.run();
    for name in ["tempo", "stabilization", "denoise", "sums:denoise_hot"] {
        assert_eq!(system(&comparison, name).verdict, SystemVerdict::Matched, "{name}");
    }
    assert_eq!(judged(&bench), (Outcome::Matched, Vec::new()));
    assert_eq!(
        comparison.phone_tail,
        Some(SceneTail {
            first_frame: 5,
            frames: 3
        })
    );
    assert_eq!(comparison.scene_tail, None);
}

#[test]
fn a_hole_in_the_middle_of_the_phone_journal_is_a_difference() {
    let bench = bench(phone_without(&["video_step"], vec![5]), paced(pc_ns, LOOK_AHEAD));
    assert_eq!(tempo_of(&bench).first_diverged, Some(5));
}

#[test]
fn a_phone_journal_cut_far_before_the_end_is_not_covered() {
    let cut: Vec<usize> = (1..=LAST).collect();
    let bench = bench(phone_without(&["shader_summary"], cut), paced(pc_ns, LOOK_AHEAD));
    let comparison = bench.run();
    // Глубина 2 + 3: прощаются не больше пяти обработанных кадров после последней сводки телефона (кадр 0).
    assert_eq!(system(&comparison, "sums:denoise_hot").first_diverged, Some(6));
}

#[test]
fn a_kind_the_phone_never_wrote_is_not_explained_by_the_end_of_its_journal() {
    let all: Vec<usize> = (0..=LAST).collect();
    let bench = bench(phone_without(&["video_step"], all), paced(pc_ns, LOOK_AHEAD));
    assert_eq!(tempo_of(&bench).first_diverged, Some(BOUNDARY));
}

/// Телефон начал шаг последнего кадра, а `video_step` записать не успел: порту кадры «взгляда вперёд» взять неоткуда.
#[test]
fn a_step_the_journal_closed_in_the_middle_of_is_a_tail_only_beyond_look_ahead() {
    for (frame, expected) in [
        (LAST, SystemVerdict::Matched),
        (LAST - LOOK_AHEAD, SystemVerdict::Diverged),
    ] {
        let phone: Change = Box::new(move |lines| {
            phone_after_the_end(LOOK_AHEAD, frame, FRAMES)(lines);
            let ns = json!(scene_ns(frame));
            lines.retain(|line| {
                !(["video_step", "denoise_frame"].iter().any(|kind| line["k"] == *kind) && line["sensor_ns"] == ns)
            });
            // Запись шага отдана после кадра камеры за концом сцены.
            for line in lines.iter_mut() {
                if line["k"] == "stab_frame" && line["sensor_ns"] == ns {
                    line["n"] = json!(3000);
                }
            }
        });
        let port = port_without((frame..FRAMES).collect(), Vec::new(), LOOK_AHEAD);
        let comparison = bench(phone, port).run();
        assert_eq!(system(&comparison, "stabilization").verdict, expected, "кадр {frame}");
    }
}

/// Замер кадра `frame` с разным вердиктом; порт дошёл только до кадра 5, ответы кадра забраны на следующем.
fn verdicts_differ_on(frame: usize) -> Bench {
    let metering = |clock: fn(usize) -> i64, verdict: &'static str, change: Change| -> Change {
        Box::new(move |lines| {
            change(lines);
            lines[0]["layers"].as_array_mut().expect("слои").push(json!("exposure"));
            let at = lines.len() - 1;
            lines.insert(
                at,
                json!({"k": "ae_metering", "n": 900, "sensor_ns": clock(frame), "verdict": verdict}),
            );
        })
    };
    let mut bench = bench(
        metering(scene_ns, "rejected_stale", paced(scene_ns, LOOK_AHEAD)),
        metering(pc_ns, "accepted", port_without(vec![6, 7], Vec::new(), LOOK_AHEAD)),
    );
    bench.selection = SystemSelection::Only(vec!["exposure".to_owned()]);
    bench
}

#[test]
fn the_verdict_of_an_answer_taken_beyond_the_port_is_a_tail() {
    let beyond = verdicts_differ_on(5).run();
    assert_eq!(system(&beyond, "exposure").verdict, SystemVerdict::Matched);
    let within = verdicts_differ_on(3).run();
    assert_eq!(system(&within, "exposure").first_diverged, Some(3));
}
