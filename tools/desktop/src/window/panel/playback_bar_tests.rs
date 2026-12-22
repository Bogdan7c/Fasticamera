//! Что панель пишет о сцене и что делают её кнопки с воспроизведением.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

use std::ops::RangeInclusive;
use std::sync::Mutex;

use camera_source::PaceOutOfRange;

use super::*;

/// Воспроизведение, которое помнит, что ему велели.
#[derive(Default)]
struct Recorded {
    commands: Mutex<Vec<String>>,
}

impl Recorded {
    fn note(&self, command: impl Into<String>) {
        self.commands.lock().expect("замок").push(command.into());
    }

    fn taken(&self) -> Vec<String> {
        std::mem::take(&mut self.commands.lock().expect("замок"))
    }
}

impl PlaybackTransport for Recorded {
    fn restart(&self) {
        self.note("restart");
    }
    fn set_end_of_material(&self, _at_end: EndOfMaterial) {
        self.note("repeat");
    }
    fn pause(&self) {
        self.note("pause");
    }
    fn resume(&self) {
        self.note("resume");
    }
    fn step_still(&self, frames: NonZeroU32) {
        self.note(format!("step_still {frames}"));
    }
    fn set_pace(&self, _pace: PlaybackPace) -> Result<(), PaceOutOfRange> {
        self.note("pace");
        Ok(())
    }
    fn speed_limits(&self) -> RangeInclusive<f64> {
        0.05..=16.0
    }
    fn freeze_time(&self) {
        self.note("freeze");
    }
    fn unfreeze_time(&self) {
        self.note("unfreeze");
    }
    fn step_frozen(&self) {
        self.note("step_frozen");
    }
    fn status(&self) -> PlaybackStatus {
        playing()
    }
}

fn playing() -> PlaybackStatus {
    PlaybackStatus {
        state: PlaybackState::Playing,
        lap: 2,
        frame: 59,
        frames_total: 120,
        recorded_fps: 30.0,
        delivered_fps: 28.5,
        lag_ms: 12.4,
        warm_up: WarmUpState::WarmingUp,
        at_end: EndOfMaterial::Repeat,
        paused: false,
        time_frozen: false,
        pace: PlaybackPace::Speed(SpeedFactor::LIFE),
        still_repeats: 0,
    }
}

#[test]
fn status_reads_in_plain_words() {
    let lines = status_lines(&playing());

    assert_eq!(lines[0], "Виток 2 · идёт");
    assert_eq!(lines[1], "Кадр 60 из 120 · 2.0 из 4.0 с");
    assert_eq!(
        lines[2],
        "скорость 1× · 28.5 из 30 к/с · отставание 12 мс · разгон: ещё не сравнимо"
    );
}

#[test]
fn a_still_frame_and_a_frozen_clock_are_named() {
    let status = PlaybackStatus {
        state: PlaybackState::StillFrame,
        paused: true,
        time_frozen: true,
        still_repeats: 7,
        pace: PlaybackPace::Unlimited,
        ..playing()
    };

    let lines = status_lines(&status);

    assert_eq!(lines[0], "Виток 2 · стоп-кадр, повтор 7 · время заморожено");
    assert!(lines[2].starts_with("предельный темп · "), "{}", lines[2]);
}

/// Подпись кнопки и то, что она делает, — по тому, стоит ли сцена; «Играть» размораживает время, замороженное командой.
#[test]
fn play_and_pause_button_resumes_and_unfreezes_what_is_stopped() {
    let transport = Recorded::default();
    let paused = PlaybackStatus {
        paused: true,
        ..playing()
    };
    let frozen = PlaybackStatus {
        time_frozen: true,
        ..playing()
    };

    for (status, label, commands) in [
        (playing(), "Пауза", vec!["pause"]),
        (paused, "Играть", vec!["resume"]),
        (frozen, "Играть", vec!["unfreeze", "resume"]),
    ] {
        assert_eq!(play_label(&status), label);
        toggle_play(&transport, &status);
        assert_eq!(transport.taken(), commands, "{label}");
    }
}

#[test]
fn one_step_moves_the_still_frame_or_steps_the_frozen_clock() {
    let transport = Recorded::default();

    step_one_frame(&transport, &playing());
    assert_eq!(transport.taken(), ["step_still 1"]);

    let frozen = PlaybackStatus {
        time_frozen: true,
        ..playing()
    };
    step_one_frame(&transport, &frozen);
    assert_eq!(transport.taken(), ["step_frozen"]);
}

#[test]
fn speed_buttons_offer_the_owner_tempos_and_the_limit() {
    let labels: Vec<&str> = pace_buttons().map(|(_, label)| label).collect();
    assert_eq!(labels, ["0,25×", "0,5×", "1×", "2×", "4×", "Предел"]);
    assert_eq!(
        pace_buttons().last().map(|(pace, _)| pace),
        Some(PlaybackPace::Unlimited)
    );
}
