//! Темп часов сцены: скорости, предельный темп с одной и двумя камерами, быстрая остановка в любом режиме.
//!
// Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;
mod playback_time_support;

use camera_source::{EndOfMaterial, PlaybackPace, PlaybackTransport, SpeedFactor};
use playback_support::*;
use playback_time_support::*;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::SyntheticAct;
use shell_contract::audio_capture::AudioCaptureSpec;
use std::time::{Duration, Instant};

/// Сколько настоящего времени занимают `count` кадров на этой скорости (от первого до последнего).
fn played_at(factor: f64, count: usize) -> (Duration, Vec<Seen>) {
    let scene = scene("speed", plain(u32::try_from(count).unwrap()));
    let mut rig = rig(&scene, |_| {});
    transport(&rig).set_pace(speed(factor)).expect("темп в пределах");
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let mut seen = frames(&viewfinder, 1);
    let started = Instant::now();
    seen.extend(frames(&viewfinder, count - 1));
    (started.elapsed(), seen)
}

#[test]
fn a_quarter_speed_and_a_fourfold_speed_change_the_tempo_and_not_the_timestamps() {
    // 12 интервалов по 16,7 мс = 200 мс съёмки; на четверти скорости — 800 мс.
    let (slow, seen) = played_at(0.25, 13);
    assert!(
        (Duration::from_millis(720)..Duration::from_millis(1_100)).contains(&slow),
        "{slow:?}"
    );
    assert!(
        seen.windows(2)
            .all(|pair| pair[1].timestamp_ns - pair[0].timestamp_ns == PERIOD_NS)
    );

    // 60 интервалов = 1 с съёмки; вчетверо быстрее — 250 мс.
    let (fast, seen) = played_at(4.0, 61);
    assert!(
        (Duration::from_millis(220)..Duration::from_millis(500)).contains(&fast),
        "{fast:?}"
    );
    assert!(
        seen.windows(2)
            .all(|pair| pair[1].timestamp_ns - pair[0].timestamp_ns == PERIOD_NS)
    );
}

#[test]
fn a_speed_outside_the_limits_is_refused_and_nothing_changes() {
    let scene = scene("limits", plain(5));
    let rig = rig(&scene, |_| {});
    let transport = transport(&rig);
    transport.set_pace(speed(2.0)).expect("темп в пределах");

    let refused = transport.set_pace(speed(100.0)).expect_err("слишком быстро");

    assert_eq!(
        (refused.requested, refused.slowest, refused.fastest),
        (100.0, 0.05, 16.0)
    );
    assert_eq!(transport.status().pace, speed(2.0));
    assert!(SpeedFactor::new(0.0).is_err() && SpeedFactor::new(f64::NAN).is_err());
}

#[test]
fn the_unlimited_pace_gives_every_frame_once_faster_than_life_with_its_gyro_already_there() {
    let scene = scene("unlimited", plain(240));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    // Поток датчика спит почти всегда: отсчёты к кадру может отдать только прокачка после прыжка часов.
    let mut rig = rig(&scene, |settings| {
        settings.services.sensor_tick = Duration::from_secs(30)
    });
    let transport = transport(&rig);
    transport.set_pace(PlaybackPace::Unlimited).expect("предельный темп");
    let gyro = gyro(&rig);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let started = Instant::now();

    let mut seen = Vec::new();
    wait_for("все кадры", || {
        if let Some(frame) = take(&viewfinder) {
            let covered = gyro.ring().latest().expect("отсчёты есть").time.as_nanos();
            // Последний отсчёт перед меткой кадра отстоит от неё не больше чем на период датчика.
            assert!(
                covered + GYRO_PERIOD_NS >= frame.timestamp_ns,
                "кадр {} обогнал гироскоп на {} нс",
                seen.len(),
                frame.timestamp_ns - covered
            );
            seen.push(frame);
        }
        (seen.len() == written.len()).then_some(())
    });

    let took = started.elapsed();
    assert!(took < Duration::from_millis(2_500), "4 с съёмки шли {took:?}");
    assert_eq!(pictures.distinct(&seen), (0..240).collect::<Vec<_>>());
    assert_one_unbroken_stream(&seen);
    assert!(
        seen.windows(2)
            .all(|pair| pair[1].timestamp_ns - pair[0].timestamp_ns == PERIOD_NS)
    );
    assert!(transport.status().delivered_fps > 90.0, "{:?}", transport.status());
}

#[test]
fn on_the_unlimited_pace_the_primary_never_runs_away_from_the_second_camera() {
    let acts = vec![
        SyntheticAct::Frames(2),
        SyntheticAct::OpenSecondary,
        SyntheticAct::Frames(240),
    ];
    let scene = scene("dual-unlimited", acts);
    let mut rig = rig(&scene, |_| {});
    transport(&rig)
        .set_pace(PlaybackPace::Unlimited)
        .expect("предельный темп");
    rig.start("2");
    open_second_camera(&mut rig);
    let main_view = rig.primary.viewfinder();
    let second_view = rig.secondary.viewfinder();

    let (mut main_at, mut second) = (0_i64, Vec::new());
    let (mut worst_apart, mut turn) = (0, 0_u32);
    wait_for("вторая дошла до конца", || {
        if let Some(frame) = take(&main_view) {
            main_at = frame.timestamp_ns;
        }
        // Вторая читается вчетверо реже основной: без затвора основная убежала бы от неё вперёд.
        turn += 1;
        if turn % 4 == 0
            && let Some(frame) = take(&second_view)
        {
            worst_apart = worst_apart.max(main_at - frame.timestamp_ns);
            second.push(frame.timestamp_ns);
        }
        (second.len() == 240).then_some(())
    });

    assert!(
        second.windows(2).all(|pair| pair[1] - pair[0] == PERIOD_NS),
        "вторая без пропусков"
    );
    // Очередь видоискателя в два кадра плюс кадр в подаче.
    assert!(worst_apart <= 4 * PERIOD_NS, "основная убежала на {worst_apart} нс");
}

#[test]
fn a_second_camera_nobody_takes_does_not_hold_the_unlimited_primary() {
    let acts = vec![
        SyntheticAct::Frames(2),
        SyntheticAct::OpenSecondary,
        SyntheticAct::Frames(240),
    ];
    let scene = scene("dual-ignored", acts);
    let mut rig = rig(&scene, |settings| settings.stall_restart = Duration::from_millis(100));
    transport(&rig)
        .set_pace(PlaybackPace::Unlimited)
        .expect("предельный темп");
    rig.start("2");
    open_second_camera(&mut rig);
    let main_view = rig.primary.viewfinder();
    let started = Instant::now();

    let _ = frames(&main_view, 240);

    // 4 с съёмки: если бы основная ждала вторую после каждого её перезапуска, ушло бы много дольше.
    assert!(
        started.elapsed() < Duration::from_millis(2_000),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn stopping_is_quick_in_every_mode_and_sound_reading_returns_on_a_standing_clock() {
    let modes: [fn(&dyn PlaybackTransport); 4] = [
        |transport| transport.pause(),
        |transport| transport.freeze_time(),
        |transport| transport.set_pace(PlaybackPace::Unlimited).expect("темп"),
        |transport| transport.set_pace(speed(0.05)).expect("темп"),
    ];
    for (number, enter) in modes.into_iter().enumerate() {
        let scene = scene_with("stop-modes", |plan| {
            plan.acts = plain(90);
            plan.with_audio = true;
        });
        let mut rig = rig(&scene, |settings| settings.at_end = EndOfMaterial::Repeat);
        let microphone = rig.source.services().audio.expect("звук сцены");
        rig.start("2");
        let _ = frames(&rig.primary.viewfinder(), 1);
        enter(transport(&rig).as_ref());
        let mut sound = microphone
            .open_stream(&AudioCaptureSpec {
                sample_rate_hz: 8_000,
                ..AudioCaptureSpec::default()
            })
            .expect("поток звука");
        let mut chunk = Vec::new();
        let started = Instant::now();
        for _ in 0..3 {
            sound.read_chunk(&mut chunk).expect("чтение");
        }
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "режим {number}: {:?}",
            started.elapsed()
        );

        let started = Instant::now();
        drop(rig);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "режим {number}: {:?}",
            started.elapsed()
        );
    }
}
