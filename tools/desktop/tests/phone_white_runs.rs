//! Обмен «вопрос о белой — ответ — указание» в темпе телефона (sim-11) и белая, продолжающаяся со старта сцены.
//!
//! Свет синтетической сцены меняется от кадра к кадру, поэтому по цели белой видно, показание какого кадра она взяла.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use camera_contract::frame_passport::FrameCaptureMeta;
use isp_model::color::dng::DngColorProfile;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticAppearance, SyntheticTruth, SyntheticWhite};
use scene_estimation::white_source::phone::white_of_hints;
use serde_json::{Value, json};
use support::gpu_turn;
use support::scenes::SceneSpec;
use support::stepped::{Run, Scene, assert_same, stamp};

const FRAMES: i64 = 60;
/// Что телефон записал: на каком кадре рендер ответил на заявку белой и на каком увидел указание из этого ответа.
/// Шаги вопросов неровные (1 — заявка, висевшая на старте), (27, 30) — указание дошло не на следующем кадре.
const EXCHANGES: [(i64, i64); 9] = [
    (1, 2),
    (4, 5),
    (8, 9),
    (17, 18),
    (23, 24),
    (27, 30),
    (36, 38),
    (42, 43),
    (50, 51),
];
/// Кадр, вытесненный из очереди телефона между ответом и указанием.
const DROPPED: i64 = 37;
const PHONE: [&str; 4] = ["--tempo", "phone", "--record", "scene"];
const EVEN: [&str; 2] = ["--record", "scene"];

fn appearance() -> SyntheticAppearance {
    SyntheticAppearance {
        white: SyntheticWhite::Walking,
        ..SyntheticAppearance::RECOGNIZABLE
    }
}

/// Цель белой (майред), которую источник «телефон» называет по кадру сцены с этим номером.
fn mired_of_frame(truth: &SyntheticTruth, frame: i64) -> f64 {
    let frames = truth.frames_of(SceneStream::Main);
    let FrameCaptureMeta::Paired(details) = frames[usize::try_from(frame).unwrap()].header.frame.capture else {
        panic!("у кадра {frame} нет ответа камеры");
    };
    let profile = DngColorProfile::from_calibration_sets(&appearance().color_calibration()).unwrap();
    1.0e6 / white_of_hints(&details.color, &profile).unwrap().temperature.0
}

/// Белое сцены на старте: слежение включено, держится значение кадра `frame`.
fn scene_white(frame: i64) -> String {
    // Значение считается по копии той же сцены: синтетика повторяет кадры побайтно.
    let probe = Scene::write_spec("white-probe", spec(None, None));
    let details = probe.truth.frames_of(SceneStream::Main)[usize::try_from(frame).unwrap()]
        .header
        .frame
        .capture;
    let FrameCaptureMeta::Paired(details) = details else {
        panic!("у кадра {frame} нет ответа камеры");
    };
    let profile = DngColorProfile::from_calibration_sets(&appearance().color_calibration()).unwrap();
    let white = white_of_hints(&details.color, &profile).unwrap();
    let source = json!({"kind": "source", "source": "phone"});
    json!({
        "held": {"setting": {"temperature": white.temperature.0, "tint": white.duv.0}, "origin": source},
        "follow_state": {"kind": "following", "source": "phone"},
        "follow_speed": 300,
        "resume_rule": "keep_last",
    })
    .to_string()
}

fn spec(journal: Option<String>, white: Option<String>) -> SceneSpec {
    SceneSpec {
        appearance: appearance(),
        journal,
        white,
        ..SceneSpec::acts(vec![SyntheticAct::Frames(u32::try_from(FRAMES).unwrap())])
    }
}

/// Журнал сцены: обмены белой, потерянный из очереди кадр и действия человека (после какого кадра и поля).
fn phone_journal(exchanges: &[(i64, i64)], acts: &[(i64, Value)]) -> String {
    phone_journal_after(&[], exchanges, acts)
}

/// То же с записями, повторёнными в начале файла журнала.
fn phone_journal_after(file_start: &[Value], exchanges: &[(i64, i64)], acts: &[(i64, Value)]) -> String {
    let key = |frame: i64| json!({"seq": frame, "sensor_ns": stamp(frame)});
    let mut lines = vec![json!({
        "k": "event", "event": "frame_lost", "reason": "queue_overflow", "seq": DROPPED, "sensor_ns": stamp(DROPPED),
    })];
    lines.extend(
        exchanges.iter().map(
            |&(answered, seen)| json!({"k": "white_exchange", "answered_on": key(answered), "seen_on": key(seen)}),
        ),
    );
    lines.extend(acts.iter().map(|(after, fields)| {
        let mut line = json!({"k": "action", "after": {"sensor_ns": stamp(*after)}});
        line.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        line
    }));
    let header = json!({"k": "header", "schema": 3, "pace_records": 1});
    let numbered = file_start
        .iter()
        .cloned()
        .chain(lines)
        .enumerate()
        .map(|(number, mut line)| {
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

/// Что белая применила на каждом кадре материала: номер кадра → запись `white_frame`.
fn white_frames(run: &Run) -> BTreeMap<i64, Value> {
    let frames: BTreeMap<i64, i64> = run
        .material()
        .into_iter()
        .map(|(pc_ns, scene_ns)| (pc_ns, (0..FRAMES).find(|&frame| stamp(frame) == scene_ns).unwrap()))
        .collect();
    run.journal()
        .into_iter()
        .filter(|line| line["k"] == "white_frame")
        .filter_map(|line| Some((*frames.get(&line["sensor_ns"].as_i64()?)?, line)))
        .collect()
}

/// Записи `white_exchange` самого прогона: (кадр ответа, кадр указания) номерами кадров сцены.
fn recorded_exchanges(run: &Run) -> Vec<(i64, i64)> {
    let frames: BTreeMap<i64, i64> = run
        .material()
        .into_iter()
        .map(|(pc_ns, scene_ns)| (pc_ns, (0..FRAMES).find(|&frame| stamp(frame) == scene_ns).unwrap()))
        .collect();
    let frame_of = |key: &Value| frames.get(&key["sensor_ns"].as_i64().unwrap()).copied();
    run.journal()
        .into_iter()
        .filter(|line| line["k"] == "white_exchange")
        .filter_map(|line| Some((frame_of(&line["answered_on"])?, frame_of(&line["seen_on"])?)))
        .collect()
}

fn mired(line: &Value, field: &str) -> f64 {
    line[field]["mired"].as_f64().unwrap()
}

/// Кадры, на которых вопрос о белой виден рендеру.
fn asked_on(frames: &BTreeMap<i64, Value>) -> BTreeSet<i64> {
    frames
        .iter()
        .filter(|(_, line)| !line["request"].is_null())
        .map(|(&frame, _)| frame)
        .collect()
}

/// Цели белой, какие были у телефона: с кадра `seen` — ответ, данный на кадре `answered`, до первого — значение старта.
/// Рендер спрашивает источник раньше, чем показывает ему кадр, поэтому ответ кадра `answered` — показание кадра перед ним.
/// Свет ходит так, что каждый новый ответ дальше прежней цели, чем мёртвая зона (5 майред), кроме первого: он равен ей.
fn phone_targets(truth: &SyntheticTruth, frames: &BTreeMap<i64, Value>) -> BTreeMap<i64, f64> {
    frames
        .keys()
        .map(|&frame| {
            let source = EXCHANGES
                .iter()
                .rev()
                .find(|&&(_, seen)| seen <= frame)
                .map_or(0, |&(answered, _)| answered - 1);
            (frame, mired_of_frame(truth, source))
        })
        .collect()
}

fn assert_targets(frames: &BTreeMap<i64, Value>, expected: &BTreeMap<i64, f64>) {
    for (frame, expected) in expected {
        let target = mired(&frames[frame], "target");
        assert!(
            (target - expected).abs() < 1.0e-6,
            "кадр {frame}: цель {target}, у телефона {expected}"
        );
    }
}

#[test]
fn the_phone_tempo_repeats_the_recorded_white_exchange_frame_by_frame() {
    let _turn = gpu_turn();
    let white = scene_white(0);
    let journal = phone_journal(&EXCHANGES, &[]);
    let scene = Scene::write_spec("white-phone", spec(Some(journal), Some(white)));
    let Some(phone) = scene.play("phone", &PHONE) else {
        return;
    };
    let frames = white_frames(&phone);
    assert!(frames.len() > 50, "обработано кадров: {}", frames.len());

    let recorded: BTreeSet<i64> = EXCHANGES.iter().map(|&(answered, _)| answered).collect();
    assert_eq!(asked_on(&frames), recorded, "вопрос виден только на кадрах телефона");
    assert_targets(&frames, &phone_targets(&scene.truth, &frames));
    // Применённая белая идёт за целью переездом, а не застывает и не прыгает.
    let (before, during) = (mired(&frames[&4], "applied"), mired(&frames[&7], "applied"));
    assert!(
        during < before && during > mired(&frames[&7], "target"),
        "{before} → {during}"
    );
    // Порт пишет те же обмены своим журналом (запись общая с телефоном).
    assert_eq!(recorded_exchanges(&phone), EXCHANGES);
    let tempo = &phone.summary["phone_tempo"]["white"];
    assert_eq!(tempo["exchanges_on_schedule"], EXCHANGES.len() as u64, "{tempo:#}");
    assert_eq!(tempo["answers_missing"], 0, "{tempo:#}");
    assert_eq!(tempo["directives_off_schedule"], 0, "{tempo:#}");

    let again = scene.play("again", &PHONE).unwrap();
    assert_same(&phone.directory, &again.directory);

    // Тот же материал в своём темпе берёт белую с других кадров: без записи обмена телефонную не получить.
    let even = scene.play("even", &EVEN).unwrap();
    let even_frames = white_frames(&even);
    let differs = phone_targets(&scene.truth, &even_frames)
        .iter()
        .filter(|&(frame, expected)| (mired(&even_frames[frame], "target") - expected).abs() > 1.0e-3)
        .count();
    assert!(differs > 10, "в своём темпе разошлось кадров: {differs}");
    // Без расписания запись называет те кадры, на которых обмен прошёл на самом деле.
    let own = recorded_exchanges(&even);
    assert!(!own.is_empty() && own != EXCHANGES, "{own:?}");
    let asked = asked_on(&even_frames);
    for (answered, seen) in own {
        assert!(asked.contains(&answered) && seen > answered, "({answered}, {seen})");
    }
}

#[test]
fn white_continues_from_the_scene_start_without_opening() {
    let _turn = gpu_turn();
    // Переход последнего указания телефона до записи: его повторяет начало файла журнала. Со скоростью слежения
    // сцены (300 мс) он не связан.
    let recorded_transition = json!({"kind": "over", "duration_ms": 120});
    let at_file_start = json!({
        "k": "white_state",
        "cause": "journal_file_start",
        "held": {"kelvin": 5000.0, "duv": 0.0, "origin": {"kind": "source", "source": "phone"}},
        "follow": {"kind": "following", "source": "phone"},
        "transition": recorded_transition,
        "resume_rule": "keep_last",
    });
    // Удерживаемое значение равно показанию первого кадра: оно в мёртвой зоне первого ответа.
    let journal = phone_journal_after(&[at_file_start], &[(0, 1)], &[]);
    let scene = Scene::write_spec("white-start", spec(Some(journal), Some(scene_white(0))));
    for (name, flags) in [("phone", PHONE.as_slice()), ("even", EVEN.as_slice())] {
        let Some(run) = scene.play(name, flags) else {
            return;
        };
        let frames = white_frames(&run);
        let held = mired_of_frame(&scene.truth, 0);
        for frame in 0..5 {
            let line = &frames[&frame];
            assert!(
                (mired(line, "applied") - held).abs() < 1.0e-6,
                "{name}, кадр {frame}: {line}"
            );
            assert!(line["cold_start"].is_null(), "{name}, кадр {frame} скрыт: {line}");
        }
        let states: Vec<Value> = run
            .journal()
            .into_iter()
            .filter(|line| line["k"] == "white_state")
            .collect();
        assert!(!states.is_empty(), "{name}: состояние белой записано");
        // До первой смены белой слежением состояние несёт переход телефона; дальше указание уже своё.
        let before_following: Vec<&Value> = states.iter().take_while(|state| state["cause"] != "followed").collect();
        assert!(!before_following.is_empty(), "{name}: {states:#?}");
        for state in before_following {
            assert_eq!(state["transition"], recorded_transition, "{name}: {state}");
        }
    }
}

#[test]
fn the_hand_in_the_middle_of_the_scene_takes_the_white_over() {
    let _turn = gpu_turn();
    let hand = json!({"action": "white_manual", "kelvin": 3000.0, "duv": 0.0, "transition": {"kind": "immediate"}});
    // Рендер отстаёт от движка на четыре кадра look-ahead: действие после кадра 31 он видит, готовя кадр 28.
    let before: Vec<(i64, i64)> = EXCHANGES.iter().copied().filter(|&(_, seen)| seen < 28).collect();
    let journal = phone_journal(&before, &[(31, hand)]);
    let scene = Scene::write_spec("white-hand", spec(Some(journal), Some(scene_white(0))));
    let Some(phone) = scene.play("phone", &PHONE) else {
        return;
    };
    let frames = white_frames(&phone);
    let by_hand = 1.0e6 / 3000.0;
    for (&frame, line) in &frames {
        let target = mired(line, "target");
        if frame >= 28 {
            assert!((target - by_hand).abs() < 1.0e-6, "кадр {frame}: {target}");
            assert!(line["request"].is_null(), "после руки вопросов нет: {line}");
        } else {
            assert!((target - by_hand).abs() > 1.0, "кадр {frame}: рука ещё не действовала");
        }
    }
    // Последний обмен до руки — (23, 24): его цель и стоит.
    assert!((mired(&frames[&27], "target") - mired_of_frame(&scene.truth, 22)).abs() < 1.0e-6);
}
