//! Факты белой для журнала: что `frame_facts` называет после `plan_frame` кадра — применённое, цель, ход перехода,
//! поколение указания, заявку и холодный старт. Проверяется то, что видно в записи `white_frame`, а не внутренности.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала"
)]

use camera_contract::white::{WhileAwaitingWhite, WhiteSourceId, WhiteTransition};

use super::test_support::{
    FAKE_ID, directive_of, fake_registry, frame, new_stream, over, request_of, runner, runner_with,
    runner_without_sources,
};
use super::*;
use scene_estimation::white_source::WhiteInputKind;

const HIDE: WhileAwaitingWhite = WhileAwaitingWhite::HideFrames;
const KEEP: WhileAwaitingWhite = WhileAwaitingWhite::KeepShowing;

fn mired_of(kelvin: f64) -> f64 {
    1.0e6 / kelvin
}

#[test]
fn without_a_directive_the_facts_say_nothing_was_applied_from_the_owner() {
    let (mut runner, _) = runner_without_sources();
    let stream = new_stream();
    runner.plan_frame(&frame(&stream, 0));
    let facts = runner.frame_facts();
    assert_eq!(facts.applied, None, "указания не было: применено запасное белое стенда");
    assert_eq!(facts.target, None);
    assert_eq!(facts.directive_generation, None);
    assert_eq!(facts.ramp_progress, None);
    assert_eq!(facts.request, None);
    assert_eq!(facts.cold_start, None, "открытия нет — писать нечего");
}

#[test]
fn an_immediate_directive_is_applied_at_once_with_its_generation_and_no_ramp() {
    let (mut runner, links) = runner();
    links
        .directives
        .publish(directive_of(6500.0, WhiteTransition::Immediate, None));
    let stream = new_stream();
    runner.plan_frame(&frame(&stream, 0));
    let facts = runner.frame_facts();
    let applied = facts.applied.expect("указание применено");
    assert!((applied.mired - mired_of(6500.0)).abs() < 1e-9, "{applied:?}");
    assert_eq!(facts.target, facts.applied, "цель и применённое совпали");
    assert_eq!(facts.ramp_progress, None);
    assert_eq!(facts.directive_generation, Some(1));
}

#[test]
fn a_smooth_transition_shows_its_progress_frame_by_frame_and_ends_on_the_target_with_the_new_generation() {
    let (mut runner, links) = runner();
    let stream = new_stream();
    links
        .directives
        .publish(directive_of(6500.0, WhiteTransition::Immediate, None));
    // Картинка видна: плавный переезд возможен (после скрытия он был бы мгновенным).
    runner.plan_frame(&frame(&stream, 0));
    runner.plan_frame(&frame(&stream, 1));
    links.directives.publish(directive_of(3000.0, over(300), None));
    let progress: Vec<Option<f32>> = (2..30)
        .map(|index| {
            runner.plan_frame(&frame(&stream, index));
            runner.frame_facts().ramp_progress
        })
        .collect();
    let first = runner.frame_facts();
    assert_eq!(
        first.directive_generation,
        Some(2),
        "поколение — последнего применённого указания"
    );
    assert_eq!(
        progress[0],
        Some(0.0),
        "кадр, принявший указание, показывает прежнюю белую"
    );
    let steps: Vec<f32> = progress.iter().map_while(|value| *value).collect();
    assert!(steps.len() >= 10, "переход идёт по меткам кадров: {progress:?}");
    assert!(steps.windows(2).all(|pair| pair[1] > pair[0]), "доля растёт: {steps:?}");
    assert!(steps.iter().all(|value| (0.0..1.0).contains(value)));
    // 300 мс при 16,7 мс на кадр — 18 кадров; дальше перехода нет, применённое — ровно цель.
    assert_eq!(progress[26], None, "переход закончен: {progress:?}");
    assert_eq!(first.applied, first.target);
    let target = first.target.expect("цель");
    assert!((target.mired - mired_of(3000.0)).abs() < 1e-9);
}

#[test]
fn the_hide_request_opening_names_hide_forced_show_and_closure_and_carries_the_request_number() {
    let limit = WhiteBalanceConfig::default().max_hidden_frames;
    let (registry, _board) = fake_registry(WhiteInputKind::ColorHints);
    let (mut runner, links) = runner_with(WhiteBalanceConfig::default(), registry);
    links.directives.publish(directive_of(
        4000.0,
        WhiteTransition::Immediate,
        Some(request_of(9, FAKE_ID, HIDE)),
    ));
    let stream = new_stream();
    let mut notes = Vec::new();
    for index in 0..i64::from(limit) + 3 {
        runner.plan_frame(&frame(&stream, index));
        let facts = runner.frame_facts();
        assert_eq!(facts.request, Some(9), "заявка ждёт ответа");
        notes.push(facts.cold_start);
    }
    let hidden = notes.iter().filter(|note| **note == Some(ColdStartNote::Hide)).count();
    assert_eq!(hidden, limit as usize, "{notes:?}");
    assert_eq!(
        notes[limit as usize],
        Some(ColdStartNote::ShowForced { hidden: limit }),
        "предел исчерпан: показ принудительный"
    );
    assert_eq!(
        notes[limit as usize + 1],
        Some(ColdStartNote::Show),
        "открытие идёт, кадры показаны"
    );
    // Заявка закрыта указанием без неё: этот кадр — последний, где открытие названо.
    links
        .directives
        .publish(directive_of(4000.0, WhiteTransition::Immediate, None));
    runner.plan_frame(&frame(&stream, 100));
    assert_eq!(runner.frame_facts().request, None);
    assert_eq!(
        runner.frame_facts().cold_start,
        None,
        "открытие закрыто — писать нечего"
    );
}

#[test]
fn a_keep_showing_request_is_a_request_but_not_an_opening() {
    let (registry, _board) = fake_registry(WhiteInputKind::ColorHints);
    let (mut runner, links) = runner_with(WhiteBalanceConfig::default(), registry);
    links.directives.publish(directive_of(
        5000.0,
        WhiteTransition::Immediate,
        Some(request_of(3, WhiteSourceId::PHONE, KEEP)),
    ));
    let stream = new_stream();
    runner.plan_frame(&frame(&stream, 0));
    let facts = runner.frame_facts();
    assert_eq!(facts.request, Some(3));
    assert_eq!(facts.cold_start, None, "кадры не прячутся: открытия нет");
    // Сама цель — белая из указания, а не из заявки.
    let target = facts.target.expect("цель");
    assert!((target.mired - mired_of(5000.0)).abs() < 1e-9);
}
