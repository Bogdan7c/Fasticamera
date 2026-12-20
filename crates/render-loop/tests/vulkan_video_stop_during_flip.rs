//! Стоп посреди переворота камеры (sim-04d, пункт 12а) на настоящем бэкенде (RADV), потоке кадров и журнале.
//!
//! Решение владельца: стоп во время переворота, когда новая камера кадров не дала, останавливает запись и сохраняет
//! файл. Кадра границы стопа не будет никогда (камера, которая должна его отдать, не стреляет), поэтому:
//! * заполнитель дописывает слоты до границы стопа и НЕ дальше неё;
//! * кодер закрывается сразу, а не по сроку хвоста (`stop_tail_timeout` — это сбой, а нормальный стоп им не бывает);
//! * порядок «стоп, затем поток ушёл» и «поток ушёл, затем стоп» дают один и тот же итог.
//!
//! Часы стенда синтетические, срок хвоста в них не наблюдаем: закрытие проверяется по числу тиков от стопа (срок хвоста —
//! 200 мс, 12 тиков по 16,7 мс), а без правки кодер не закрылся бы вовсе.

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
use render_loop::viewfinder::VideoPathPhase;

/// Тиков от принятого стопа до закрытия кодера, дольше которых закрытие — уже не «сразу» (срок хвоста — 12 тиков).
const CLOSE_WITHIN_TICKS: usize = 6;
/// Период кадра стенда, нс.
const PERIOD_NS: i64 = live_orientation_rig::FRAME_STEP_NS;

/// Итог прогона: граница стопа, число тиков до закрытия, счётчик срока хвоста и журнал.
struct StopRun {
    boundary_ns: i64,
    ticks_to_close: usize,
    stop_tail_timeouts: u64,
    file: flight_journal_rig::JournalFile,
}

/// Прогон: запись идёт, поток камеры уходит, стоп принимается в порядке `stop_first` (до ухода потока или после него).
fn stop_during_a_flip(stop_first: bool, label: &str) -> Option<StopRun> {
    let probe = SwitchBench::journal_probe(label);
    let mut stand = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_1])?;
    stand.start_recording();
    stand.ticks(16);
    let boundary_ns;
    if stop_first {
        // Стоп принят, а кадры его хвоста ещё в окне стабилизатора; и сразу поток уходит.
        stand.stop_with_frames();
        boundary_ns = stand.bench.now_ns;
        stand.lose_stream();
    } else {
        // Поток ушёл, прошло полсотни миллисекунд тишины, и только потом стоп.
        stand.lose_stream();
        stand.silent_ticks(3);
        stand.stop_with_frames();
        boundary_ns = stand.bench.now_ns;
    }
    let mut ticks_to_close = 0;
    while stand.bench.probe().phase != VideoPathPhase::Armed && ticks_to_close < 30 {
        stand.silent_ticks(1);
        ticks_to_close += 1;
    }
    let stop_tail_timeouts = stand.bench.probe().stop_tail_timeouts;
    let file = stand.finish(probe);
    Some(StopRun {
        boundary_ns,
        ticks_to_close,
        stop_tail_timeouts,
        file,
    })
}

/// Общие проверки итога: закрыт сразу, без срока хвоста, последний слот файла не позже границы и не дальше периода от неё.
fn assert_closed_at_the_boundary(run: &StopRun) {
    assert!(
        run.ticks_to_close <= CLOSE_WITHIN_TICKS,
        "кодер закрылся за {} тиков после стопа, а должен сразу",
        run.ticks_to_close
    );
    assert_eq!(
        run.stop_tail_timeouts, 0,
        "нормальный стоп посреди переворота не зависший хвост"
    );
    assert!(
        run.file.events("stop_tail_timeout").is_empty(),
        "в журнале нет сбоя хвоста: {:?}",
        run.file.events("stop_tail_timeout")
    );
    let submits = queued_encoder_submits(&run.file);
    let (last_pts, _) = submits.last().expect("в файл поданы кадры");
    assert!(
        *last_pts <= run.boundary_ns,
        "последний слот файла ({last_pts}) позже границы стопа ({}) на {} нс",
        run.boundary_ns,
        last_pts - run.boundary_ns
    );
    assert!(
        run.boundary_ns - *last_pts < PERIOD_NS,
        "файл дописан до границы: последний слот ({last_pts}) не дальше периода от границы ({})",
        run.boundary_ns
    );
}

#[test]
fn a_stop_accepted_after_the_stream_left_closes_the_file_at_the_boundary_without_a_timeout() {
    let Some(run) = stop_during_a_flip(false, "stop-after-stream-gone") else {
        return;
    };
    assert_closed_at_the_boundary(&run);
    // Окно между последним живым кадром и границей закрыто заполнителем перехода, а не пропущено.
    let kinds: Vec<String> = queued_encoder_submits(&run.file)
        .into_iter()
        .map(|(_, kind)| kind)
        .collect();
    assert_eq!(
        kinds.last().map(String::as_str),
        Some("held_transition"),
        "последний слот файла — слот заполнителя: {kinds:?}"
    );
}

#[test]
fn a_stream_that_left_right_after_the_stop_gives_the_same_result() {
    let Some(run) = stop_during_a_flip(true, "stream-gone-after-stop") else {
        return;
    };
    assert_closed_at_the_boundary(&run);
    assert!(
        !run.file.events("frame_discarded").is_empty(),
        "кадры хвоста, застрявшие в окне стабилизатора, выброшены и названы"
    );
}
