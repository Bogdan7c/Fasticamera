//! Тесты паузы `pre_record_ms`: путь взведён, стабилизатор работает, а `Record` нажимается не раньше срока.
//! Часы — время тика сценария (`obs.now`), как у соседних тестов шага: тест идёт без реального ожидания.

use super::*;

/// Настройки записи с паузой перед нажатием.
fn settings_with_pre_record(pre_record_ms: u64) -> RecordSettings {
    RecordSettings {
        pre_record: Duration::from_millis(pre_record_ms),
        ..settings(1_000, &[], &[])
    }
}

/// Сколько прошло по часам сценария от первого тика до тика, на котором нажат `Record`; `None` — не нажат за лимит.
fn press_delay(pre_record_ms: u64) -> (Option<Duration>, Vec<Sent>) {
    let (mut step, _slot) = step_with(settings_with_pre_record(pre_record_ms));
    let mut phone = Phone::new();
    let started = phone.obs.now;
    for _ in 0..400 {
        let tick_time = phone.obs.now;
        phone.tick(&mut step);
        if phone.shutter_taps == 1 {
            return (Some(tick_time - started), phone.log);
        }
    }
    (None, phone.log)
}

#[test]
fn record_is_pressed_only_after_the_pause_counted_from_the_armed_path() {
    let (immediate, _) = press_delay(0);
    let (paused, log) = press_delay(5_000);

    let immediate = immediate.expect("без паузы Record нажат");
    let paused = paused.expect("после паузы Record нажат");
    assert!(
        paused >= Duration::from_millis(5_000),
        "Record нажат раньше срока: {paused:?} при паузе 5000 мс"
    );
    assert!(
        paused <= Duration::from_millis(5_000) + immediate + 2 * TICK,
        "после паузы шаг идёт обычным путём без лишних задержек: {paused:?} против {immediate:?} без паузы"
    );
    assert!(
        immediate < Duration::from_millis(2_000),
        "без паузы поведение прежнее — Record сразу: {immediate:?}"
    );
    // Пока пауза идёт, шаг молчит: ни окна замера, ни маски, ни нажатий; окно начинается ПОСЛЕ паузы, чтобы пауза
    // не попала в сводки окна.
    let window_at = log.iter().position(|sent| *sent == Sent::Window).expect("окно начато");
    let shutter_at = log
        .iter()
        .position(|sent| *sent == Sent::Shutter)
        .expect("Record нажат");
    assert!(window_at < shutter_at, "окно по-прежнему перед Record: {log:?}");
    assert!(log.len() < 5, "во время паузы шаг ничего не посылал: {log:?}");
}

#[test]
fn the_pause_does_not_start_while_the_path_is_not_armed() {
    let (mut step, _slot) = step_with(settings_with_pre_record(2_000));
    let mut phone = Phone::new();
    // Путь не показывает живую картинку: пауза не идёт, шаг ждёт взвода.
    phone.obs.shows_live = false;
    for _ in 0..40 {
        phone.tick(&mut step);
    }
    assert_eq!(phone.shutter_taps, 0, "путь не взведён — Record не нажат");
    assert_eq!(step.stage(), "WaitArmed", "пауза не начиналась");

    // Взвелось: пауза считается от этого момента, а не от старта шага (прошли уже 4 с).
    phone.obs.shows_live = true;
    let armed_time = phone.obs.now;
    let mut pressed_at = None;
    for _ in 0..200 {
        let tick_time = phone.obs.now;
        phone.tick(&mut step);
        if phone.shutter_taps == 1 {
            pressed_at = Some(tick_time);
            break;
        }
    }
    let delay = pressed_at.expect("Record нажат") - armed_time;
    assert!(
        delay >= Duration::from_millis(2_000),
        "пауза считается от взвода: {delay:?}"
    );
}

#[test]
fn a_planned_pause_is_waited_out_within_the_step_timeout_budget() {
    let (step, _slot) = step_with(settings_with_pre_record(60_000));
    // Стадия паузы законно длится `pre_record_ms`; остальные — обычные 20 секунд.
    assert_eq!(step.stage_timeout(), STAGE_TIMEOUT, "до взвода обычный срок стадии");
    let mut waiting = step;
    let mut phone = Phone::new();
    phone.tick(&mut waiting);
    assert_eq!(waiting.stage(), "PreRecordWait");
    assert_eq!(waiting.stage_timeout(), Duration::from_millis(60_000) + STAGE_TIMEOUT);
}

#[test]
fn the_plan_pause_reaches_the_record_settings() {
    let plan: VideoBudgetPlan = serde_json::from_str(r#"{"pre_record_ms":2500}"#).expect("план");
    assert_eq!(RecordSettings::of(&plan).pre_record, Duration::from_millis(2_500));
    assert_eq!(
        RecordSettings::of(&VideoBudgetPlan::default()).pre_record,
        Duration::ZERO
    );
}
