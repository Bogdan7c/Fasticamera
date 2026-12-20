//! Пауза записи рядом с уходом потока камеры (sim-04d, пункт 9) на настоящем бэкенде, потоке кадров и журнале.
//!
//! * Пауза, и сразу поток ушёл: кадры хвоста ДО паузы, застрявшие в окне стабилизатора, названы выбросами
//!   `frame_discarded`; потеря файла считается только у тех из них, что файлу причитались (метка раньше паузы).
//! * Поток ушёл, и сразу пауза ДОЛЬШЕ предохранителя заполнителя (2 с), новая камера вернулась во время паузы: после
//!   снятия паузы в файле нет дыры, зазор закрыт заполнителем (найдено на телефоне 20.12.2026: стоп-кадр 0,16–0,23 с).
//! * Поток ушёл ВО ВРЕМЯ паузы (на телефоне хватает миллисекунды между паузой и уходом камеры), пауза снята, а новая
//!   камера ещё молчит: окно заполнителя открывается со снятием паузы, дыры в файле нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod camera_switch_rig;
mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use camera_switch_rig::{BACK_2, FRONT_1, SwitchBench, queued_encoder_submits};

/// Глубина окна «взгляда вперёд» стенда: столько кадров хвоста застревает в нём перед паузой.
const WINDOW: usize = live_orientation_rig::LOOK_AHEAD;

#[test]
fn the_tail_before_a_pause_that_is_cut_by_the_stream_leaving_is_named_and_only_owed_frames_are_file_losses() {
    let probe = SwitchBench::journal_probe("pause-then-stream-gone");
    let Some(mut stand) = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_1]) else {
        return;
    };
    stand.start_recording();
    stand.ticks(16);
    // Пауза на последнем кадре: кадры окна стабилизатора, снятые раньше паузы, ещё не записаны; поток уходит сразу.
    let paused_at = stand.pause_now();
    stand.lose_stream();
    stand.silent_ticks(2);
    let diagnostics = stand.bench.probe();
    let file = stand.finish(probe);

    let discarded = file.events("frame_discarded");
    let named: Vec<(i64, &str)> = discarded
        .iter()
        .map(|record| {
            (
                record["sensor_ns"].as_i64().expect("sensor_ns"),
                record["cause"].as_str().expect("cause"),
            )
        })
        .collect();
    let stream_ended: Vec<i64> = named
        .iter()
        .filter(|(_, cause)| *cause == "stream_ended")
        .map(|(sensor_ns, _)| *sensor_ns)
        .collect();
    assert_eq!(
        stream_ended.len(),
        WINDOW,
        "хвост до паузы в окне назван целиком: {named:?}"
    );
    // Потеря файла — только кадры, которым пауза ещё не мешала записаться (метка раньше паузы).
    let owed = stream_ended.iter().filter(|sensor_ns| **sensor_ns < paused_at).count();
    assert!(
        owed > 0,
        "сценарий честен: часть хвоста причиталась файлу: {stream_ended:?}, пауза {paused_at}"
    );
    assert_eq!(
        diagnostics.drops_render_not_live,
        u64::try_from(owed).expect("число"),
        "потеря файла считает причитавшиеся кадры, но не кадр границы паузы"
    );
    assert_eq!(
        diagnostics.lookahead_frames_discarded,
        u64::try_from(WINDOW).expect("число")
    );
}

#[test]
fn a_stream_that_left_during_a_pause_is_covered_by_the_filler_after_the_resume() {
    let probe = SwitchBench::journal_probe("pause-stream-gone-resume");
    let Some(mut stand) = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_1]) else {
        return;
    };
    stand.start_recording();
    stand.ticks(16);
    let paused_at = stand.pause_now();
    stand.lose_stream();
    stand.silent_ticks(6);
    stand.resume_now(paused_at);
    // Камера молчит ещё 30 периодов после снятия паузы, затем приходит новый поток.
    stand.silent_ticks(30);
    stand.begin_stream_of(FRONT_1);
    stand.ticks(8);
    let file = stand.finish(probe);
    let submits = queued_encoder_submits(&file);
    // До паузы переворотов не было, поэтому любой слот заполнителя в файле — после снятия паузы.
    let held_after_resume = submits.iter().filter(|(_, kind)| kind == "held_transition").count();
    assert!(
        held_after_resume >= 25,
        "камера молчала 30 периодов после снятия паузы, файл всё это время пишет заполнитель: {held_after_resume}"
    );
    let pts: Vec<i64> = submits.iter().map(|(pts, _)| *pts).collect();
    for pair in pts.windows(2) {
        let step = pair[1] - pair[0];
        assert!(
            step > 0 && step < 2 * live_orientation_rig::FRAME_STEP_NS,
            "шаг меток файла {step} нс: стоп-кадр или метка назад"
        );
    }
}

#[test]
fn a_long_pause_in_the_middle_of_a_flip_leaves_no_hole_in_the_file() {
    let probe = SwitchBench::journal_probe("flip-long-pause-resume");
    let Some(mut stand) = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_1]) else {
        return;
    };
    stand.start_recording();
    stand.ticks(16);
    // Поток ушёл, через несколько периодов нажата пауза; новая камера приходит, пока запись стоит на паузе.
    stand.lose_stream();
    stand.silent_ticks(6);
    let paused_at = stand.pause_now();
    stand.silent_ticks(20);
    stand.begin_stream_of(FRONT_1);
    // Пауза заведомо дольше предохранителя заполнителя: 2 с и ещё запас.
    let pause_ticks = usize::try_from(2_500_000_000 / live_orientation_rig::FRAME_STEP_NS).expect("число тиков");
    stand.ticks(pause_ticks);
    stand.resume_now(paused_at);
    stand.ticks(12);
    let file = stand.finish(probe);

    let submits = queued_encoder_submits(&file);
    let held = submits.iter().filter(|(_, kind)| kind == "held_transition").count();
    assert!(held > 0, "зазор переворота закрыт заполнителем: {submits:?}");
    let pts: Vec<i64> = submits.iter().map(|(pts, _)| *pts).collect();
    assert!(
        pts.windows(2).all(|pair| pair[1] > pair[0]),
        "метки файла только растут: {pts:?}"
    );
    let widest_step = pts.windows(2).map(|pair| pair[1] - pair[0]).max().expect("кадры есть");
    assert!(
        widest_step < 2 * live_orientation_rig::FRAME_STEP_NS,
        "между соседними кадрами файла меньше двух периодов, а не стоп-кадр: {widest_step} нс"
    );
    // Заполнитель и кадр камеры делят кольцо шагов: заполнитель не имеет права вытеснить кадр, который уже на подходе.
    assert!(
        file.events("frame_lost").is_empty(),
        "снятие паузы не теряет кадров: {:?}",
        file.events("frame_lost")
    );
}

#[test]
fn a_flip_made_entirely_inside_a_pause_leaves_neither_a_hole_nor_a_lost_frame() {
    let probe = SwitchBench::journal_probe("flip-inside-pause");
    let Some(mut stand) = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_1]) else {
        return;
    };
    stand.start_recording();
    stand.ticks(16);
    // След с телефона: пауза, через миллисекунду камера ушла, новая вернулась ещё на паузе, продолжение — позже.
    let paused_at = stand.pause_now();
    stand.lose_stream();
    stand.silent_ticks(24);
    stand.begin_stream_of(FRONT_1);
    let pause_ticks = usize::try_from(2_500_000_000 / live_orientation_rig::FRAME_STEP_NS).expect("число тиков");
    stand.ticks(pause_ticks);
    stand.resume_now(paused_at);
    stand.ticks(16);
    let file = stand.finish(probe);

    assert!(
        file.events("frame_lost").is_empty(),
        "снятие паузы не теряет кадров: {:?}",
        file.events("frame_lost")
    );
    let submits = queued_encoder_submits(&file);
    assert!(
        submits.iter().any(|(_, kind)| kind == "held_transition"),
        "хвост старой камеры выброшен переворотом, его место закрывает заполнитель: {submits:?}"
    );
    for pair in submits.windows(2) {
        let step = pair[1].0 - pair[0].0;
        assert!(
            step > 0 && step < 2 * live_orientation_rig::FRAME_STEP_NS,
            "шаг меток файла {step} нс между {pair:?}: стоп-кадр или метка назад"
        );
    }
}
