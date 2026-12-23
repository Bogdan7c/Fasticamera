//! Темп «как на телефоне» (E51) на синтетической сцене с подложенным журналом: из очереди теряются названные кадры,
//! ответы видеокарты учитываются на кадрах телефона, прогон повторяется побитово.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use raw_series::scene::synthetic::SyntheticAct;
use serde_json::{Value, json};
use support::gpu_turn;
use support::stepped::{Run, Scene, assert_same, stamp};

const FRAMES: i64 = 40;
/// Кадры, вытесненные из очереди телефона: пара подряд и одиночный.
const DROPPED: [i64; 3] = [12, 13, 30];
const PHONE: [&str; 2] = ["--tempo", "phone"];
const RECORDING: [&str; 4] = ["--tempo", "phone", "--record", "whole"];
/// Запись по действиям сцены (их нет): видео идёт без кодера — так играет сверка.
const NOT_RECORDING: [&str; 4] = ["--tempo", "phone", "--record", "scene"];

/// Кадры, которые телефон обработал.
fn processed(dropped: &[i64]) -> Vec<i64> {
    (0..FRAMES).filter(|frame| !dropped.contains(frame)).collect()
}

/// Что телефон записал: ответ каждого обработанного кадра учтён через `delay` обработанных кадров.
fn phone_answers(dropped: &[i64], delay: usize) -> BTreeMap<i64, i64> {
    let processed = processed(dropped);
    processed
        .iter()
        .zip(processed.iter().skip(delay))
        .map(|(&source, &taken_on)| (source, taken_on))
        .collect()
}

/// Журнал сцены с записями «время железа»; `decisions` — записи решений телефона, порт их не читает.
fn phone_journal(dropped: &[i64], delay: usize, decisions: &[Value]) -> String {
    let key = |frame: i64| json!({"seq": frame, "sensor_ns": stamp(frame)});
    let mut lines: Vec<Value> = dropped
        .iter()
        .map(|&frame| {
            json!({"k": "event", "event": "frame_lost", "reason": "queue_overflow", "seq": frame,
                   "sensor_ns": stamp(frame)})
        })
        .collect();
    lines.extend(
        phone_answers(dropped, delay)
            .into_iter()
            .map(|(source, taken_on)| json!({"k": "answers_taken", "source": key(source), "taken_on": key(taken_on)})),
    );
    lines.extend_from_slice(decisions);
    let header = json!({"k": "header", "schema": 3, "pace_records": 1});
    let numbered = lines.into_iter().enumerate().map(|(number, mut line)| {
        let fields = line.as_object_mut().unwrap();
        fields.insert("t".to_owned(), json!(number + 1));
        fields.insert("n".to_owned(), json!(number + 1));
        line
    });
    std::iter::once(header)
        .chain(numbered)
        .map(|line| format!("{line}\n"))
        .collect()
}

fn phone_scene(label: &str, dropped: &[i64], delay: usize) -> Scene {
    let acts = vec![SyntheticAct::Frames(u32::try_from(FRAMES).unwrap())];
    Scene::write(label, acts, phone_journal(dropped, delay, &[]))
}

/// Номер кадра сцены по метке прогона; кадров подготовки и повторов здесь нет.
fn frame_of(run: &Run) -> impl Fn(&Value) -> Option<i64> {
    let frames: BTreeMap<i64, i64> = run
        .material()
        .into_iter()
        .map(|(pc_ns, scene_ns)| (pc_ns, (0..FRAMES).find(|&frame| stamp(frame) == scene_ns).unwrap()))
        .collect();
    move |sensor_ns| frames.get(&sensor_ns.as_i64()?).copied()
}

/// Кадры материала, у которых в журнале прогона есть запись вида `kind`.
fn frames_with(run: &Run, kind: impl Fn(&Value) -> bool) -> BTreeSet<i64> {
    let frame = frame_of(run);
    run.journal()
        .iter()
        .filter(|line| kind(line))
        .filter_map(|line| frame(&line["sensor_ns"]))
        .collect()
}

fn stepped(line: &Value) -> bool {
    line["k"] == "video_step"
}

fn overflowed(line: &Value) -> bool {
    line["event"] == "frame_lost" && line["reason"] == "queue_overflow"
}

/// Когда прогон учёл ответы: кадр-источник → кадр-получатель.
fn answers_taken(run: &Run) -> BTreeMap<i64, i64> {
    let frame = frame_of(run);
    run.journal()
        .iter()
        .filter(|line| line["k"] == "answers_taken")
        .filter_map(|line| {
            Some((
                frame(&line["source"]["sensor_ns"])?,
                frame(&line["taken_on"]["sensor_ns"])?,
            ))
        })
        .collect()
}

/// Решения экспозиции по замерам: кадр замера → первый кадр, решение которого на него опирается.
fn exposure_decisions(run: &Run) -> BTreeMap<i64, i64> {
    let frame = frame_of(run);
    let mut decisions = BTreeMap::new();
    for line in run.journal().iter().filter(|line| line["k"] == "ae_frame") {
        let measured = frame(&line["proposal"]["measured_sensor_ns"]);
        if let (Some(measured), Some(decided)) = (measured, frame(&line["sensor_ns"])) {
            decisions.entry(measured).or_insert(decided);
        }
    }
    decisions
}

#[test]
fn the_recorded_frames_are_lost_from_the_queue_and_the_rest_are_processed() {
    let _turn = gpu_turn();
    let scene = phone_scene("tempo-drop", &DROPPED, 1);
    let Some(phone) = scene.play("phone", &NOT_RECORDING) else {
        return;
    };
    let even = scene.play("even", &["--record", "scene"]).unwrap();
    let dropped = BTreeSet::from(DROPPED);

    assert_eq!(frames_with(&phone, overflowed), dropped);
    // Последние кадры остаются в look-ahead (записи нет — хвост дожимать некому) в обоих прогонах одинаково.
    let even_stepped = frames_with(&even, stepped);
    assert!(
        even_stepped.len() >= 30 && dropped.is_subset(&even_stepped),
        "{even_stepped:?}"
    );
    assert_eq!(
        frames_with(&phone, stepped),
        even_stepped.difference(&dropped).copied().collect(),
        "вытесненный кадр не обрабатывается, все остальные — да"
    );
    assert_eq!(
        frames_with(&phone, |line| line["k"] == "camera_frame").len(),
        usize::try_from(FRAMES).unwrap(),
        "опубликованы все кадры: движок видит и вытесненные"
    );
    assert_eq!(phone.summary["phone_tempo"]["frames_dropped"], 3, "{}", phone.summary);
    assert_eq!(frames_with(&even, overflowed), BTreeSet::new());
    assert_eq!(even.summary["phone_tempo"], Value::Null);
}

#[test]
fn answers_and_the_decisions_on_them_come_as_late_as_on_the_phone() {
    let _turn = gpu_turn();
    let scene = phone_scene("tempo-late", &[], 2);
    let Some(phone) = scene.play("phone", &NOT_RECORDING) else {
        return;
    };
    let even = scene.play("even", &["--record", "scene"]).unwrap();

    let taken = answers_taken(&phone);
    let taken_even = answers_taken(&even);
    let stepped_frames = frames_with(&even, stepped);
    let mut checked = 0;
    for (source, taken_on) in phone_answers(&[], 2) {
        // Кадры, оставшиеся в look-ahead, не готовились: получателя у ответа нет ни в одном прогоне.
        if !stepped_frames.contains(&taken_on) {
            continue;
        }
        assert_eq!(taken.get(&source), Some(&taken_on), "ответ кадра {source}: {taken:?}");
        assert_eq!(taken_even.get(&source), Some(&(source + 1)), "«ровно», кадр {source}");
        checked += 1;
    }
    assert!(checked >= 30, "проверено ответов: {checked}");
    // Замер меняет решения не раньше, чем учтён его ответ: на кадре-получателе — в обоих прогонах. Картинка
    // синтетической сцены не меняется, поэтому решение по замеру здесь одно, по первому кадру.
    assert_eq!(exposure_decisions(&phone).get(&0), Some(&2), "телефон: замер кадра 0");
    assert_eq!(exposure_decisions(&even).get(&0), Some(&1), "«ровно»: замер кадра 0");
    let tempo = &phone.summary["phone_tempo"];
    assert_eq!(
        (
            &tempo["answers_early"],
            &tempo["answers_late"],
            &tempo["answers_skipped"]
        ),
        (&json!(0), &json!(0), &json!(0)),
        "{tempo}"
    );
    // Каждый записанный ответ куда-то попал: кадры из look-ahead остались в хвосте.
    let count = |name: &str| tempo[name].as_u64().unwrap();
    assert_eq!(
        count("answers_on_schedule") + count("answers_never_taken"),
        u64::try_from(phone_answers(&[], 2).len()).unwrap(),
        "{tempo}"
    );
    assert_eq!(tempo["delays"]["2"], tempo["answers_on_schedule"], "{tempo}");
    assert!(tempo["answers_on_schedule"].as_u64().unwrap() >= 30, "{tempo}");
}

#[test]
fn three_frames_of_delay_fit_the_slot_ring_and_a_longer_one_is_named_as_a_deviation() {
    let _turn = gpu_turn();
    let scene = phone_scene("tempo-deep", &[], 3);
    let Some(run) = scene.play("plain", &NOT_RECORDING) else {
        return;
    };
    let tempo = &run.summary["phone_tempo"];
    assert_eq!(
        (&tempo["answers_early"], &tempo["answers_late"]),
        (&json!(0), &json!(0)),
        "{tempo}"
    );
    assert!(tempo["answers_on_schedule"].as_u64().unwrap() >= 30, "{tempo}");

    // С записью прогон доходит до конца. Пока кодер набирает look-ahead, выбор слота закреплён за взятой у него
    // картинкой, и ответы первых кадров приходится забирать раньше; дальше — снова в срок.
    let recording = scene.play("recording", &RECORDING).unwrap();
    assert_eq!(recording.summary["steps"]["frames"], FRAMES, "{}", recording.summary);
    let pictures = |run: &Run| run.lines("video-sums.jsonl").len();
    let even = scene.play("recording-even", &["--record", "whole"]).unwrap();
    assert!(pictures(&even) > 20, "запись шла: {}", pictures(&even));
    assert_eq!(
        pictures(&recording),
        pictures(&even),
        "придержанные ответы кадров файла не отнимают"
    );
    assert_eq!(recording.summary["phone_tempo"]["answers_late"], 0);
    let taken = answers_taken(&recording);
    let settled: Vec<(i64, i64)> = phone_answers(&[], 3)
        .into_iter()
        .filter(|(source, _)| (10..30).contains(source))
        .collect();
    for (source, taken_on) in settled {
        assert_eq!(taken.get(&source), Some(&taken_on), "кадр {source}: {taken:?}");
    }

    // Дольше, чем держит кольцо слотов: ответ приходится забрать раньше, чем на телефоне, — это названо.
    let deeper = phone_scene("tempo-deeper", &[], 5);
    let run = deeper.play("plain", &NOT_RECORDING).unwrap();
    let tempo = &run.summary["phone_tempo"];
    assert_eq!(run.summary["steps"]["frames"], FRAMES, "{}", run.summary);
    assert!(tempo["answers_early"].as_u64().unwrap() > 20, "{tempo}");
    assert!(
        run.lines("replay.jsonl")
            .iter()
            .any(|line| line["kind"] == "notice" && line["key"] == "tempo.deviation"),
        "отступление названо пометкой прогона"
    );
}

#[test]
fn a_phone_tempo_run_repeats_bit_for_bit_under_load() {
    let _turn = gpu_turn();
    let scene = phone_scene("tempo-verify", &DROPPED, 2);
    let Some(run) = scene.play("probe", &RECORDING) else {
        return;
    };
    let out = scene.scratch.path().join("verify");
    let output = scene
        .tool("verify", &RECORDING)
        .args(["--interference", "all"])
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    assert_eq!(output.status.code(), Some(0), "{report:#}");
    assert_same(&out.join("a"), &out.join("b"));
    assert_same(&run.directory, &out.join("b"));
}

#[test]
fn the_phone_decisions_in_the_journal_change_nothing() {
    let _turn = gpu_turn();
    let scene = phone_scene("tempo-decisions", &DROPPED, 2);
    let Some(clean) = scene.play("clean", &NOT_RECORDING) else {
        return;
    };
    // Та же сцена на том же месте, но журнал полон чужих решений с нелепыми значениями.
    let decisions: Vec<Value> = (0..FRAMES)
        .flat_map(|frame| {
            let sensor_ns = stamp(frame);
            [
                json!({"k": "denoise_frame", "seq": frame, "sensor_ns": sensor_ns, "outcome": "restarted"}),
                json!({"k": "answer_fate", "seq": frame, "sensor_ns": sensor_ns, "slot": 99}),
                json!({"k": "ae_frame", "seq": frame, "sensor_ns": sensor_ns, "bias_ev": 9.0}),
                json!({"k": "ae_metering", "seq": frame, "sensor_ns": sensor_ns, "verdict": "rejected"}),
                json!({"k": "ae_request", "exposure_ns": 1, "iso": 1}),
            ]
        })
        .collect();
    let journal = phone_journal(&DROPPED, 2, &decisions);
    std::fs::remove_dir_all(&scene.path).unwrap();
    let spec = support::scenes::SceneSpec {
        journal: Some(journal),
        ..support::scenes::SceneSpec::acts(vec![SyntheticAct::Frames(u32::try_from(FRAMES).unwrap())])
    };
    support::scenes::write_scene_from(&scene.path, "tempo-decisions", spec);
    let spoiled = scene.play("spoiled", &NOT_RECORDING).unwrap();

    assert_same(&clean.directory, &spoiled.directory);
}

#[test]
fn a_scene_without_pace_records_is_refused_and_photo_mode_is_named() {
    let _turn = gpu_turn();
    let old = Scene::write(
        "tempo-old",
        vec![SyntheticAct::Frames(8)],
        format!("{}\n", json!({"k": "header", "schema": 3})),
    );
    let refused = old
        .tool("play", &PHONE)
        .arg("--run-dir")
        .arg(old.scratch.path().join("refused"))
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let errors = String::from_utf8_lossy(&refused.stderr);
    assert!(errors.contains("pace_records"), "{errors}");

    let scene = phone_scene("tempo-photo", &[], 2);
    let Some(photo) = scene.play("photo", &["--tempo", "phone", "--mode", "photo"]) else {
        return;
    };
    let notes = photo.summary["phone_tempo"]["notes"].to_string();
    assert!(notes.contains("фото-режим"), "{}", photo.summary);
}
