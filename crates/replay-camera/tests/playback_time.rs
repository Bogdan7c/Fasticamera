//! Часы сцены в деле: метки как записаны, вставки времени, стоп-кадр с шагом и конец сцены, заморозка с точным
//! шагом. Темп и остановка — в `playback_tempo.rs`.
//!
// Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;
mod playback_time_support;

use camera_source::{EndOfMaterial, NoticeKind, PlaybackState};
use playback_support::*;
use playback_time_support::*;
use raw_frame_stream::CameraLossBeforeFrame;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::SyntheticAct;
use shell_contract::clock::BoottimeNanos;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

#[test]
fn the_first_lap_carries_the_recorded_timestamps_bit_for_bit() {
    let scene = scene("as-recorded", plain(20));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 20);

    let expected: Vec<i64> = written
        .iter()
        .map(|frame| frame.header.frame.sensor_timestamp.as_nanos())
        .collect();
    let arrived: Vec<i64> = seen.iter().map(|frame| frame.timestamp_ns).collect();
    assert_eq!(arrived, expected);
    let journal = rig.finish();
    let began = lines(&journal, "stream_began");
    assert_eq!(began[0]["leg"]["pc_ns"], began[0]["leg"]["scene_ns"], "сдвиг ноль");
}

#[test]
fn a_start_slower_than_the_lead_in_shows_a_positive_shift_in_the_journal() {
    let scene = scene("late-start", plain(6));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = rig(&scene, |settings| settings.clock_lead_in = Duration::ZERO);
    std::thread::sleep(Duration::from_millis(80));
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 6);

    let first_recorded = written[0].header.frame.sensor_timestamp.as_nanos();
    let shift = seen[0].timestamp_ns - first_recorded;
    assert!(shift >= 80_000_000, "сдвиг {shift}");
    assert_eq!(
        seen[5].timestamp_ns - written[5].header.frame.sensor_timestamp.as_nanos(),
        shift,
        "сдвиг в отрезке один"
    );
    let journal = rig.finish();
    let leg = &lines(&journal, "stream_began")[0]["leg"];
    assert_eq!(
        leg["pc_ns"].as_i64().unwrap() - leg["scene_ns"].as_i64().unwrap(),
        shift
    );
}

#[test]
fn laps_and_an_application_stop_never_go_back_in_time_and_keep_the_intervals() {
    let scene = scene("inserted-time", plain(10));
    let mut rig = rig(&scene, |settings| settings.at_end = EndOfMaterial::Repeat);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let mut seen = frames(&viewfinder, 15);
    rig.backend.stop_repeating().expect("остановка");
    std::thread::sleep(Duration::from_millis(80));
    seen.extend(std::iter::from_fn(|| take(&viewfinder)));
    let before_stop = seen.len();
    rig.request(&auto_controls());
    seen.extend(frames(&viewfinder, 10));

    let mut inside = 0;
    for (number, pair) in seen.windows(2).enumerate() {
        let gap = pair[1].timestamp_ns - pair[0].timestamp_ns;
        assert!(gap > 0, "назад времени не бывает");
        // Интервалы сцены внутри отрезка не меняются; на стыке витка и после простоя время только добавляется.
        if pair[1].stream == pair[0].stream && number + 1 != before_stop {
            assert_eq!(gap, PERIOD_NS);
            inside += 1;
        }
    }
    assert!(inside >= 18, "{inside}");
    let across_stop = seen[before_stop].timestamp_ns - seen[before_stop - 1].timestamp_ns;
    assert!(across_stop >= 80_000_000, "простой вставлен в метки: {across_stop}");
}

#[test]
fn a_pause_is_a_still_frame_of_the_same_stream_and_resume_loses_nothing() {
    let scene = scene("still", plain(60));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let mut seen = frames(&viewfinder, 10);

    transport.pause();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(250)));
    let status = transport.status();
    assert_eq!(status.state, PlaybackState::StillFrame);
    assert!(status.paused);
    assert!(status.still_repeats >= 8, "повторов {}", status.still_repeats);
    assert_eq!(still_notice(&rig), Some(NoticeKind::NotComparable));
    let stood_on = pictures.last(&seen);
    let held = pictures
        .indices(&seen)
        .iter()
        .filter(|&&index| index == stood_on)
        .count();
    assert!(held >= 9, "кадр повторялся {held} раз");

    transport.resume();
    pictures.take_until(&viewfinder, &mut seen, 59);

    assert_one_unbroken_stream(&seen);
    assert_eq!(pictures.distinct(&seen), (0..60).collect::<Vec<_>>());
    // Темп и на стыках записанный: повтор и первый кадр после паузы встают ровно через интервал сцены.
    for pair in seen.windows(2) {
        assert_eq!(pair[1].timestamp_ns - pair[0].timestamp_ns, PERIOD_NS);
    }
    assert_eq!(still_notice(&rig), None);
    drop(transport);
    let journal = rig.finish();
    let commands: Vec<&str> = lines(&journal, "control")
        .iter()
        .map(|line| line["command"].as_str().unwrap())
        .collect();
    assert_eq!(commands, ["pause", "resume"]);
    let repeated = lines(&journal, "frame")
        .into_iter()
        .filter(|line| !line["repeat"].is_null())
        .count();
    assert_eq!(repeated, seen.len() - 60);
    assert_eq!(lines(&journal, "stream_began").len(), 1);
}

#[test]
fn a_pause_before_the_first_frame_stands_on_it() {
    let scene = scene("still-first", plain(20));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    let transport = transport(&rig);
    transport.pause();
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();

    let mut seen = frames(&viewfinder, 8);
    assert_eq!(pictures.distinct(&seen), [0]);

    transport.resume();
    pictures.take_until(&viewfinder, &mut seen, 19);
    assert_one_unbroken_stream(&seen);
    assert_eq!(pictures.distinct(&seen), (0..20).collect::<Vec<_>>());
}

#[test]
fn a_still_step_moves_the_scene_by_exactly_that_many_frames() {
    let scene = scene("still-step", plain(60));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let mut seen = frames(&viewfinder, 5);
    transport.pause();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(100)));
    let stood_on = pictures.last(&seen);

    for (frames_to_step, expected) in [(3, stood_on + 3), (1, stood_on + 4)] {
        transport.step_still(NonZeroU32::new(frames_to_step).unwrap());
        seen.extend(collect_for(&viewfinder, Duration::from_millis(150)));
        assert_eq!(pictures.last(&seen), expected, "и снова стоит");
        assert_eq!(transport.status().state, PlaybackState::StillFrame);
    }

    assert_one_unbroken_stream(&seen);
    assert_eq!(pictures.distinct(&seen), (0..=stood_on + 4).collect::<Vec<_>>());
}

#[test]
fn an_exact_step_delivers_one_frame_and_between_steps_time_stands() {
    let scene = scene("frozen", plain(60));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let time = rig.source.time();
    let mut seen = frames(&viewfinder, 5);
    transport.freeze_time();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(50)));
    let stood = time.instant();
    assert!(collect_for(&viewfinder, Duration::from_millis(150)).is_empty());
    assert_eq!(time.instant(), stood, "часы стоят");
    assert!(transport.status().time_frozen);

    for _ in 0..3 {
        let previous = pictures.last(&seen);
        transport.step_frozen();
        let stepped = collect_for(&viewfinder, Duration::from_millis(80));
        assert_eq!(stepped.len(), 1, "ровно один кадр");
        assert_eq!(pictures.index_from(previous, &stepped[0]), previous + 1);
        // Часы перенеслись ровно к сроку этого кадра и снова встали.
        let deadline = stepped[0].timestamp_ns + i64::try_from(DELIVERY_DELAY.as_nanos()).unwrap();
        assert_eq!(time.boottime().expect("BOOTTIME"), BoottimeNanos::from_nanos(deadline));
        seen.extend(stepped);
    }

    transport.unfreeze_time();
    pictures.take_until(&viewfinder, &mut seen, 59);
    assert_one_unbroken_stream(&seen);
    assert_eq!(pictures.distinct(&seen), (0..60).collect::<Vec<_>>());
}

/// Один точный шаг на паузе: ровно один новый кадр, следующий по сцене, и часы — ровно на его сроке.
#[test]
fn an_exact_step_on_a_pause_moves_the_scene_and_the_still_frame_stays_on_the_new_one() {
    let scene = scene("frozen-paused", plain(60));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let time = rig.source.time();
    let mut seen = frames(&viewfinder, 5);
    transport.pause();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(100)));
    transport.freeze_time();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(100)));

    for _ in 0..3 {
        let previous = pictures.last(&seen);
        transport.step_frozen();
        let stepped = collect_for(&viewfinder, Duration::from_millis(80));
        assert_eq!(stepped.len(), 1, "ровно один кадр");
        assert_eq!(
            pictures.index_from(previous, &stepped[0]),
            previous + 1,
            "сцена сдвинулась"
        );
        let deadline = stepped[0].timestamp_ns + i64::try_from(DELIVERY_DELAY.as_nanos()).unwrap();
        assert_eq!(time.boottime().expect("BOOTTIME"), BoottimeNanos::from_nanos(deadline));
        assert!(transport.status().paused, "паузу шаг не снимает");
        seen.extend(stepped);
    }

    let stood_on = pictures.last(&seen);
    transport.unfreeze_time();
    let held = collect_for(&viewfinder, Duration::from_millis(150));
    assert!(held.len() >= 4, "стоп-кадр идёт: {}", held.len());
    seen.extend(held);
    assert_eq!(pictures.last(&seen), stood_on, "стоит уже на новом кадре");
    assert_one_unbroken_stream(&seen);
}

/// Шаг заказали, пока подавался повтор стоп-кадра: повтор заказ не съедает, следующий кадр сцены приходит.
#[test]
fn an_exact_step_ordered_while_a_still_repeat_is_on_its_way_is_not_lost() {
    let scene = scene("frozen-mid-delivery", plain(60));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let mut seen = frames(&viewfinder, 5);
    transport.pause();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(100)));
    let stood_on = pictures.last(&seen);

    let ordered = std::sync::Arc::clone(&transport);
    rig.events.on_next_capture(move || ordered.step_frozen());
    seen.extend(collect_for(&viewfinder, Duration::from_millis(150)));

    assert!(transport.status().time_frozen, "шаг заказан посреди подачи");
    assert_eq!(pictures.last(&seen), stood_on + 1, "заказанный кадр подан");
    assert_one_unbroken_stream(&seen);
}

/// Конец сцены без повтора: сдвигать нечего — ни кадра, ни хода часов, и шаг не «выстреливает» после включения повтора.
#[test]
fn an_exact_step_at_the_end_of_the_scene_moves_nothing_and_is_not_saved_up() {
    let scene = scene("frozen-end", plain(8));
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let time = rig.source.time();
    let first = frames(&viewfinder, 8);
    transport.freeze_time();
    let _ = collect_for(&viewfinder, Duration::from_millis(100));
    let stood = time.instant();

    transport.step_frozen();
    assert!(
        collect_for(&viewfinder, Duration::from_millis(100)).is_empty(),
        "кадра нет"
    );
    assert_eq!(time.instant(), stood, "часы стоят");
    assert_eq!(transport.status().state, PlaybackState::HoldingLastFrame);

    transport.set_end_of_material(EndOfMaterial::Repeat);
    assert!(
        collect_for(&viewfinder, Duration::from_millis(100)).is_empty(),
        "старый шаг не остался"
    );
    transport.step_frozen();
    let again = collect_for(&viewfinder, Duration::from_millis(150));
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].bytes, first[0].bytes, "новый виток с первого кадра");
}

/// Две камеры одной сцены: каждый точный шаг даёт по одному новому кадру от обеих — и без паузы, и на паузе.
#[test]
fn an_exact_step_gives_one_new_frame_from_each_of_two_cameras() {
    let acts = vec![
        SyntheticAct::Frames(2),
        SyntheticAct::OpenSecondary,
        SyntheticAct::Frames(90),
    ];
    let scene = scene("dual-step", acts);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    open_second_camera(&mut rig);
    let main_view = rig.primary.viewfinder();
    let second_view = rig.secondary.viewfinder();
    let transport = transport(&rig);
    let both = |duration: Duration| {
        let (mut main, mut second) = (Vec::new(), Vec::new());
        let until = Instant::now() + duration;
        while Instant::now() < until {
            main.extend(take(&main_view));
            second.extend(take(&second_view));
            std::thread::sleep(Duration::from_micros(500));
        }
        (main, second)
    };
    let number = |frame: &Seen| frame.details.expect("ответ").result.frame_number.0;
    both(Duration::from_millis(300));

    for paused in [false, true] {
        if paused {
            transport.pause();
        }
        transport.freeze_time();
        let (main, second) = both(Duration::from_millis(150));
        let mut last_main = main.last().map(|frame| (frame.bytes.clone(), number(frame)));
        let mut last_second = second.last().map(|frame| (frame.bytes.clone(), number(frame)));
        for step in 0..4 {
            transport.step_frozen();
            let (main, second) = both(Duration::from_millis(100));
            assert_eq!((main.len(), second.len()), (1, 1), "пауза {paused}, шаг {step}");
            for (last, seen) in [(&mut last_main, &main[0]), (&mut last_second, &second[0])] {
                if let Some((bytes, previous)) = last.as_ref() {
                    assert_ne!(&seen.bytes, bytes, "кадр новый: пауза {paused}, шаг {step}");
                    assert_eq!(number(seen), previous + 1);
                }
                *last = Some((seen.bytes.clone(), number(seen)));
            }
        }
        transport.unfreeze_time();
        transport.resume();
        both(Duration::from_millis(100));
    }
}

#[test]
fn a_frozen_clock_never_expires_the_stall_deadline() {
    let scene = scene("frozen-stall", plain(40));
    let mut rig = rig(&scene, |settings| settings.stall_restart = Duration::from_millis(60));
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let mut seen = frames(&viewfinder, 3);
    transport.freeze_time();
    seen.extend(collect_for(&viewfinder, Duration::from_millis(50)));
    // Шагов заказано больше, чем влезет в очередь, а приложение не берёт кадры дольше срока простоя.
    for _ in 0..6 {
        transport.step_frozen();
    }
    std::thread::sleep(Duration::from_millis(300));
    seen.extend(collect_for(&viewfinder, Duration::from_millis(150)));

    assert_one_unbroken_stream(&seen);
    assert!(
        rig.source
            .notices()
            .snapshot()
            .iter()
            .all(|notice| notice.key.as_str() != "pace.stall")
    );
}

#[test]
fn a_still_frame_shows_a_motionless_phone_and_the_recorded_shake_returns() {
    let scene = scene("still-gyro", plain(90));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    let gyro = gyro(&rig);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let mut seen = frames(&viewfinder, 10);
    transport.pause();
    let held = collect_for(&viewfinder, Duration::from_millis(300));
    let still_from = held[held.len() / 3].timestamp_ns;
    let still_to = held.last().unwrap().timestamp_ns;
    seen.extend(held);
    transport.resume();
    pictures.take_until(&viewfinder, &mut seen, 60);
    std::thread::sleep(Duration::from_millis(20));

    let samples = |from: i64, to: i64| {
        gyro.ring()
            .samples_between(BoottimeNanos::from_nanos(from), BoottimeNanos::from_nanos(to))
    };
    let resting = samples(still_from, still_to);
    let expected = usize::try_from((still_to - still_from) / GYRO_PERIOD_NS).unwrap();
    assert!(
        resting.len() + 3 >= expected,
        "темп датчика: {} из {expected}",
        resting.len()
    );
    assert!(resting.iter().all(|sample| {
        let velocity = sample.velocity;
        (velocity.x_rad_per_s, velocity.y_rad_per_s, velocity.z_rad_per_s) == (0.0, 0.0, 0.0)
    }));
    let last = seen.last().unwrap().timestamp_ns;
    let moving = samples(last - 10 * PERIOD_NS, last);
    assert!(
        moving.iter().any(|sample| sample.velocity.x_rad_per_s != 0.0),
        "качания вернулись"
    );
    assert_eq!(gyro.ring().stats().rejected_out_of_order, 0);
}

#[test]
fn restart_on_a_still_frame_shows_the_first_frame_and_stands() {
    let scene = scene("still-restart", plain(40));
    let written = recorded(&scene.truth, SceneStream::Main);
    let pictures = Pictures::of(&written);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let _ = frames(&viewfinder, 12);
    transport.pause();

    transport.restart();
    let _ = collect_for(&viewfinder, Duration::from_millis(100));
    let shown = frames(&viewfinder, 4);

    assert!(shown.iter().all(|frame| pictures.index_from(0, frame) == 0));
    assert_eq!(transport.status().lap, 2);
}

#[test]
fn the_end_without_repeat_is_the_same_still_frame_until_repeat_is_allowed() {
    let scene = scene("end-still", plain(8));
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = transport(&rig);
    let first = frames(&viewfinder, 8);
    let held = frames(&viewfinder, 5);
    assert_eq!(transport.status().state, PlaybackState::HoldingLastFrame);
    assert_eq!(still_notice(&rig), Some(NoticeKind::NotComparable));
    assert!(
        held.iter()
            .all(|frame| frame.bytes == first[7].bytes && frame.stream == first[7].stream)
    );

    transport.set_end_of_material(EndOfMaterial::Repeat);
    let again = wait_for("новый виток", || {
        take(&viewfinder).filter(|frame| frame.stream != first[0].stream)
    });

    assert_eq!(again.bytes, first[0].bytes);
    wait_for("пометка снята", || {
        take(&viewfinder);
        still_notice(&rig).is_none().then_some(())
    });
}

#[test]
fn the_second_camera_stands_with_the_first_one_and_goes_on_without_a_new_stream() {
    let acts = vec![
        SyntheticAct::Frames(2),
        SyntheticAct::OpenSecondary,
        SyntheticAct::Frames(90),
    ];
    let scene = scene("dual-still", acts);
    let mut rig = rig(&scene, |_| {});
    rig.start("2");
    open_second_camera(&mut rig);
    let main_view = rig.primary.viewfinder();
    let second_view = rig.secondary.viewfinder();
    let transport = transport(&rig);
    let (mut main, mut second) = (Vec::new(), Vec::new());
    let both = |main: &mut Vec<Seen>, second: &mut Vec<Seen>, duration: Duration| {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            main.extend(take(&main_view));
            second.extend(take(&second_view));
            std::thread::sleep(Duration::from_micros(500));
        }
    };
    both(&mut main, &mut second, Duration::from_millis(300));
    transport.pause();
    both(&mut main, &mut second, Duration::from_millis(100));
    let (main_stood, second_stood) = (main.len(), second.len());
    both(&mut main, &mut second, Duration::from_millis(250));
    let second_held = &second[second_stood..];
    assert!(
        second_held.len() >= 10,
        "вторая подаёт стоп-кадр: {}",
        second_held.len()
    );
    assert!(second_held.iter().all(|frame| frame.bytes == second_held[0].bytes));
    assert!(
        main[main_stood..]
            .iter()
            .all(|frame| frame.bytes == main[main_stood].bytes)
    );

    transport.resume();
    both(&mut main, &mut second, Duration::from_millis(300));

    for seen in [&main, &second] {
        assert!(seen.windows(2).all(|pair| pair[1].stream == pair[0].stream));
        assert!(seen.windows(2).all(|pair| pair[1].timestamp_ns > pair[0].timestamp_ns));
        assert!(
            seen.iter()
                .all(|frame| !matches!(frame.loss, CameraLossBeforeFrame::Lost { .. }))
        );
    }
    // Ни один кадр второй не пропущен и не повторён после паузы: новых подряд столько же, сколько разных.
    let mut pictures: Vec<&[u8]> = second.iter().map(|frame| frame.bytes.as_slice()).collect();
    pictures.dedup();
    let recorded_second = recorded(&scene.truth, SceneStream::Secondary);
    let expected: Vec<Vec<u8>> = recorded_second
        .iter()
        .map(|frame| LAYOUT.frame_bytes(SceneStream::Secondary, frame.header.frame.sequence))
        .take(pictures.len())
        .collect();
    assert_eq!(pictures, expected.iter().map(Vec::as_slice).collect::<Vec<_>>());
    // И пара не разъехалась.
    let apart = (main.last().unwrap().timestamp_ns - second.last().unwrap().timestamp_ns).abs();
    assert!(apart <= 2 * PERIOD_NS, "{apart}");
}
