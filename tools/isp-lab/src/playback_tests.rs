//! Тесты автомата проигрывания: порядок кадров и правила памяти стадий.

use super::*;

/// Проигрывает автомат до `limit` работ и возвращает их.
fn run(playback: &mut Playback, limit: usize) -> Vec<FrameWork> {
    let mut works = Vec::new();
    for _ in 0..limit {
        let work = playback.next_work();
        if work == FrameWork::Idle {
            break;
        }
        playback.done(work);
        works.push(work);
    }
    works
}

fn process(index: u64, memory: MemoryContinuity) -> FrameWork {
    FrameWork::Process { index, memory }
}

#[test]
fn opening_shows_the_first_frame_with_fresh_memory_and_waits() {
    let mut playback = Playback::new(5, 4);
    assert_eq!(run(&mut playback, 10), vec![process(0, MemoryContinuity::ResetBefore)]);
    assert_eq!(playback.state(), PlayState::Paused);
}

#[test]
fn playing_goes_in_order_and_the_loop_jump_resets_memory() {
    let mut playback = Playback::new(3, 4);
    run(&mut playback, 1);
    playback.command(PlaybackCommand::Play);
    assert_eq!(
        run(&mut playback, 4),
        vec![
            process(1, MemoryContinuity::Continue),
            process(2, MemoryContinuity::Continue),
            process(0, MemoryContinuity::ResetBefore),
            process(1, MemoryContinuity::Continue),
        ]
    );
}

#[test]
fn stop_at_end_pauses_on_the_last_frame_and_play_restarts() {
    let mut playback = Playback::new(3, 4);
    playback.command(PlaybackCommand::SetLoop(LoopMode::StopAtEnd));
    playback.command(PlaybackCommand::Play);
    assert_eq!(run(&mut playback, 10).len(), 3);
    assert_eq!(playback.state(), PlayState::Paused);
    assert_eq!(playback.shown(), Some(2));
    playback.command(PlaybackCommand::Play);
    assert_eq!(playback.next_work(), process(0, MemoryContinuity::ResetBefore));
}

#[test]
fn step_forward_continues_memory_and_step_back_rerenders_with_warmup() {
    let mut playback = Playback::new(10, 4);
    run(&mut playback, 1);
    for _ in 0..6 {
        playback.command(PlaybackCommand::StepForward);
        run(&mut playback, 1);
    }
    assert_eq!(playback.shown(), Some(6));
    playback.command(PlaybackCommand::StepForward);
    assert_eq!(playback.next_work(), process(7, MemoryContinuity::Continue));
    run(&mut playback, 1);
    playback.command(PlaybackCommand::StepBackward);
    assert_eq!(
        playback.next_work(),
        FrameWork::Rerender {
            warmup_from: 2,
            index: 6
        }
    );
}

#[test]
fn seek_resets_memory_playing_and_rerenders_paused() {
    let mut playback = Playback::new(100, 8);
    run(&mut playback, 1);
    playback.command(PlaybackCommand::Seek(50));
    assert_eq!(
        playback.next_work(),
        FrameWork::Rerender {
            warmup_from: 42,
            index: 50
        }
    );
    run(&mut playback, 1);
    playback.command(PlaybackCommand::Play);
    playback.command(PlaybackCommand::Seek(500));
    assert_eq!(playback.next_work(), process(99, MemoryContinuity::ResetBefore));
}

#[test]
fn settings_change_rerenders_on_pause_only() {
    let mut playback = Playback::new(10, 3);
    run(&mut playback, 1);
    playback.command(PlaybackCommand::StepForward);
    run(&mut playback, 1);
    playback.settings_changed();
    assert_eq!(
        playback.next_work(),
        FrameWork::Rerender {
            warmup_from: 0,
            index: 1
        }
    );
    run(&mut playback, 1);
    playback.command(PlaybackCommand::Play);
    playback.settings_changed();
    assert_eq!(playback.next_work(), process(2, MemoryContinuity::Continue));
}

#[test]
fn tempo_is_a_fraction_of_capture_rate() {
    assert_eq!(Tempo::from_fraction(2.0), Tempo::REAL_TIME);
    assert_eq!(Tempo::from_fraction(0.5).fraction(), 0.5);
    assert_eq!(Tempo::from_fraction(f64::NAN).fraction(), 0.1);
    let empty = Playback::new(0, 4);
    assert_eq!(empty.next_work(), FrameWork::Idle);
}

#[test]
fn a_failed_frame_keeps_the_shown_frame_and_pauses() {
    let mut playback = Playback::new(5, 2);
    run(&mut playback, 1);
    playback.command(PlaybackCommand::Play);
    let work = playback.next_work();
    assert_eq!(work, process(1, MemoryContinuity::Continue));
    playback.abandon(work);
    assert_eq!(playback.shown(), Some(0), "несостоявшийся кадр не считается показанным");
    assert_eq!(playback.state(), PlayState::Paused);
    assert_eq!(playback.next_work(), FrameWork::Idle);
    // Шаг вперёд после сбоя снова просит тот же кадр с продолжением памяти: показанный кадр — по-прежнему 0.
    playback.command(PlaybackCommand::StepForward);
    assert_eq!(playback.next_work(), process(1, MemoryContinuity::Continue));
}

#[test]
fn after_a_failed_first_frame_a_settings_change_asks_for_the_first_frame_again() {
    let mut playback = Playback::new(5, 2);
    let first = playback.next_work();
    playback.abandon(first);
    assert_eq!(playback.next_work(), FrameWork::Idle);
    playback.settings_changed();
    assert_eq!(playback.next_work(), process(0, MemoryContinuity::ResetBefore));
}
