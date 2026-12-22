//! Кадры сцены доходят до потребителя: все, по разу, байт в байт, со своими ответами и своими дырами.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use camera_contract::flash::FlashShotId;
use camera_contract::three_a::RequestOrigin;
use camera_core::backend::{BackendEvent, ConfigureFailure, DeviceGeneration};
use camera_source::{EndOfMaterial, NoticeKind, PlaybackState, WarmUpState};
use playback_support::*;
use raw_frame_stream::CameraLossBeforeFrame;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticFrameLayout, raw_result_blob};
use replay_camera::device::VirtualDevicePlan;

const LAYOUT: SyntheticFrameLayout = SyntheticFrameLayout::SMALL;

#[test]
fn every_recorded_frame_arrives_once_bit_for_bit_with_its_own_answer() {
    let scene = scene("every-frame", plain(24));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    let generation = rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), written.len());

    let first_shift = seen[0].timestamp_ns - written[0].header.frame.sensor_timestamp.as_nanos();
    for (arrived, original) in seen.iter().zip(&written) {
        let header = original.header.frame;
        assert_eq!(arrived.camera, "2");
        assert_eq!(arrived.bytes, LAYOUT.frame_bytes(SceneStream::Main, header.sequence));
        // Метки переведены на часы ПК одним сдвигом: интервалы съёмки сохранены.
        assert_eq!(arrived.timestamp_ns, header.sensor_timestamp.as_nanos() + first_shift);
        let replayed = arrived.details.expect("ответ камеры спарен").result;
        let recorded = header.capture.details().expect("ответ записан").result;
        assert_eq!(replayed.frame_number, recorded.frame_number);
        assert_eq!(replayed.exposure_time, recorded.exposure_time);
        assert_eq!(replayed.sensitivity_iso, recorded.sensitivity_iso);
        assert_eq!(replayed.three_a.request_ticket, recorded.three_a.request_ticket);
        assert_eq!(replayed.three_a.exposure_stamp, recorded.three_a.exposure_stamp);
        assert_eq!(
            replayed.sensor_timestamp.map(|at| at.as_nanos()),
            Some(arrived.timestamp_ns)
        );
        assert_eq!(
            arrived.full_result,
            Some(raw_result_blob(SceneStream::Main, header.sequence))
        );
    }
    let completed: Vec<i64> = rig
        .events
        .all()
        .into_iter()
        .map(|event| match event {
            BackendEvent::CaptureCompleted { session, result } => {
                assert_eq!(session, generation, "событие несёт поколение своей сессии");
                result.sensor_timestamp.expect("метка").as_nanos()
            }
            other => panic!("лишнее событие: {other:?}"),
        })
        .collect();
    let arrived: Vec<i64> = seen.iter().map(|frame| frame.timestamp_ns).collect();
    // Конец без повтора — стоп-кадр: его повторы тоже кадры камеры, поэтому сверяются первые по числу кадров сцены.
    assert_eq!(
        completed[..arrived.len()],
        arrived,
        "движок получил ответ каждого кадра с той же меткой"
    );

    let transport = rig.source.transport().expect("у сцены есть управление");
    wait_for("замерший конец", || {
        (transport.status().state == PlaybackState::HoldingLastFrame).then_some(())
    });
    let held = frames(&rig.primary.viewfinder(), 2);
    assert!(
        held.iter().all(|frame| frame.bytes == seen[23].bytes),
        "после конца повторяется последний кадр"
    );
    assert_eq!(transport.status().frame, 23);
    assert_eq!(transport.status().frames_total, 24);

    let journal = rig.finish();
    assert_eq!(journal[0]["kind"], "raw_scene");
    let delivered: Vec<_> = lines(&journal, "frame")
        .into_iter()
        .filter(|line| line["repeat"].is_null())
        .collect();
    assert_eq!(delivered.len(), written.len());
    assert!(delivered.iter().all(|line| line["outcome"] == "delivered"));
    assert!(delivered.iter().all(|line| line["scene_stream"] == "main"));
    assert_eq!(delivered[5]["recorded_sequence"], written[5].header.frame.sequence.0);
}

#[test]
fn scene_keeps_its_tempo() {
    let scene = scene("tempo", plain(30));
    let mut rig = Rig::new(&scene);
    let started = Instant::now();
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 30);

    // 29 интервалов по 16,7 мс — быстрее сцена играться не должна.
    let span = Duration::from_nanos(u64::try_from(seen[29].timestamp_ns - seen[0].timestamp_ns).unwrap());
    assert!(span >= Duration::from_millis(480), "{span:?}");
    assert!(
        started.elapsed() >= span,
        "кадры не обгоняют свои метки: {:?}",
        started.elapsed()
    );
}

#[test]
fn camera_loss_stays_a_hole_and_is_named() {
    let acts = vec![
        SyntheticAct::Frames(20),
        SyntheticAct::CameraLoss(NonZeroU32::new(2).unwrap()),
        SyntheticAct::Frames(6),
    ];
    let scene = scene("camera-loss", acts);
    let mut rig = Rig::new(&scene);
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 26);

    assert_eq!(seen[20].loss, CameraLossBeforeFrame::Lost { frames: 2 });
    assert_eq!(seen[20].timestamp_ns - seen[19].timestamp_ns, 3 * 16_666_667);
    assert!(
        seen[1..20]
            .iter()
            .all(|frame| !matches!(frame.loss, CameraLossBeforeFrame::Lost { .. }))
    );
    let journal = rig.finish();
    let gaps = lines(&journal, "gap");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["cause"], "camera_lost");
    assert_eq!(gaps[0]["frames"], 2);
    assert_eq!(gaps[0]["before_index"], 20);
}

#[test]
fn a_recording_pause_starts_a_new_stream_and_is_named() {
    let acts = vec![
        SyntheticAct::Frames(6),
        SyntheticAct::Pause { steps: 60 },
        SyntheticAct::Frames(6),
    ];
    let scene = scene("pause", acts);
    let mut rig = Rig::new(&scene);
    let started = Instant::now();
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 12);

    assert_ne!(
        seen[5].stream, seen[6].stream,
        "память алгоритмов через паузу не переносится"
    );
    // Секунда паузы записи вживую не ждётся (часы перепрыгивают её), а метки остаются записанными.
    let took = started.elapsed();
    assert!(took < Duration::from_millis(800), "{took:?}");
    let written = recorded(&scene.truth, SceneStream::Main);
    for (frame, original) in seen.iter().zip(&written) {
        assert_eq!(frame.timestamp_ns, original.header.frame.sensor_timestamp.as_nanos());
    }
    assert!(
        rig.source
            .notices()
            .snapshot()
            .iter()
            .any(|notice| notice.kind == NoticeKind::NotComparable && notice.key.as_str() == "recorder_lost")
    );
    let journal = rig.finish();
    assert!(
        lines(&journal, "stream_began")
            .iter()
            .any(|line| line["cause"] == "recording_resumed")
    );
    let gaps = lines(&journal, "gap");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["cause"], "paused");
}

#[test]
fn a_slow_consumer_loses_nothing_and_the_lag_is_visible() {
    let scene = scene("slow", plain(30));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = rig.source.transport().expect("управление");

    let mut seen = Vec::new();
    let mut worst_lag = 0.0_f64;
    for _ in 0..written.len() {
        // Вдвое медленнее сцены.
        std::thread::sleep(Duration::from_millis(33));
        seen.extend(frames(&viewfinder, 1));
        worst_lag = worst_lag.max(transport.status().lag_ms);
    }

    for (arrived, original) in seen.iter().zip(&written) {
        assert_eq!(
            arrived.bytes,
            LAYOUT.frame_bytes(SceneStream::Main, original.header.frame.sequence)
        );
    }
    assert!(
        seen.windows(2).all(|pair| pair[0].stream == pair[1].stream),
        "поток не пересоздавался"
    );
    assert!(worst_lag > 100.0, "отставание видно: {worst_lag}");
}

#[test]
fn an_application_that_stops_taking_frames_gets_a_new_stream_from_the_same_place() {
    let scene = scene("stall", plain(40));
    let journal = scene.root.0.join("replay.jsonl");
    let mut settings = config(&journal);
    settings.stall_restart = Duration::from_millis(100);
    let mut rig = Rig::with(&VirtualDevicePlan::single(scene.directory()), settings);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();

    let before = frames(&viewfinder, 3);
    std::thread::sleep(Duration::from_millis(500));
    let after = frames(&viewfinder, 3);

    assert_ne!(before[0].stream, after[2].stream, "поток начат заново");
    assert!(
        rig.source
            .notices()
            .snapshot()
            .iter()
            .any(|notice| notice.kind == NoticeKind::Pace),
        "{:?}",
        rig.source.notices().snapshot()
    );
    let journal = rig.finish();
    assert!(
        lines(&journal, "stream_began")
            .iter()
            .any(|line| line["cause"] == "stalled")
    );
}

#[test]
fn three_laps_keep_timestamps_and_numbers_growing() {
    let scene = scene("laps", plain(10));
    let journal = scene.root.0.join("replay.jsonl");
    let mut settings = config(&journal);
    settings.at_end = EndOfMaterial::Repeat;
    let mut rig = Rig::with(&VirtualDevicePlan::single(scene.directory()), settings);
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 30);

    let numbers: Vec<i64> = seen
        .iter()
        .map(|frame| frame.details.expect("ответ").result.frame_number.0)
        .collect();
    assert!(numbers.windows(2).all(|pair| pair[1] > pair[0]), "{numbers:?}");
    assert!(seen.windows(2).all(|pair| pair[1].timestamp_ns > pair[0].timestamp_ns));
    for index in 0..10 {
        assert_eq!(seen[index].bytes, seen[index + 10].bytes);
        assert_eq!(seen[index].bytes, seen[index + 20].bytes);
    }
    assert_eq!(seen[0].stream, seen[9].stream);
    assert_ne!(seen[9].stream, seen[10].stream, "новый виток — новый поток");
    assert_ne!(seen[19].stream, seen[20].stream);
    assert_eq!(rig.source.transport().expect("управление").status().lap, 3);
}

#[test]
fn the_end_holds_the_last_frame_until_told_to_start_over() {
    let scene = scene("restart", plain(8));
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = rig.source.transport().expect("управление");

    let first = frames(&viewfinder, 8);
    wait_for("конец", || {
        take(&viewfinder);
        (transport.status().state == PlaybackState::HoldingLastFrame).then_some(())
    });
    let held = frames(&viewfinder, 3);
    assert!(
        held.iter()
            .all(|frame| frame.bytes == first[7].bytes && frame.stream == first[7].stream),
        "конец — стоп-кадр того же потока"
    );

    transport.restart();
    // Повторы, уже стоявшие в очереди на момент команды, принадлежат прежнему потоку и сбрасываются вместе с ним.
    let second_start = wait_for("новый виток", || {
        take(&viewfinder).filter(|frame| frame.stream != first[0].stream)
    });
    let mut second = vec![second_start];
    second.extend(frames(&viewfinder, 7));

    assert_eq!(second[0].bytes, first[0].bytes);
    assert_ne!(second[0].stream, first[0].stream);
    assert_eq!(transport.status().lap, 2);
}

#[test]
fn a_scene_started_from_the_beginning_reports_its_warm_up() {
    let acts = vec![
        SyntheticAct::Frames(5),
        SyntheticAct::EndWarmUp,
        SyntheticAct::Frames(5),
    ];
    let scene = scene("warm", acts);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = rig.source.transport().expect("управление");

    let _ = frames(&viewfinder, 2);
    assert_eq!(transport.status().warm_up, WarmUpState::WarmingUp);
    let _ = frames(&viewfinder, 8);
    wait_for("разгон пройден", || {
        (transport.status().warm_up == WarmUpState::Passed).then_some(())
    });

    // Перенастройка той же камеры посреди сцены: продолжаем с места, но память набрана на других кадрах.
    transport.restart();
    let _ = frames(&viewfinder, 3);
    rig.start("2");
    let _ = frames(&viewfinder, 1);
    wait_for("поток с середины", || {
        (transport.status().warm_up == WarmUpState::StartedMidway).then_some(())
    });
}

#[test]
fn a_recorded_one_shot_frame_plays_as_part_of_the_stream() {
    let acts = vec![
        SyntheticAct::Frames(3),
        SyntheticAct::OneShot(RequestOrigin::FlashStill { shot: FlashShotId(7) }),
        SyntheticAct::Frames(3),
    ];
    let scene = scene("one-shot", acts);
    let mut rig = Rig::new(&scene);
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 7);

    for frame in &seen {
        assert_eq!(
            frame.details.expect("ответ").result.three_a.origin,
            RequestOrigin::Repeating
        );
    }
}

#[test]
fn a_fenced_buffer_is_not_overwritten_until_the_fence_signals() {
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use shell_contract::sync_fence::GpuReleaseFence;

    let scene = scene("fence", plain(10));
    let journal = scene.root.0.join("replay.jsonl");
    let mut settings = config(&journal);
    settings.at_end = EndOfMaterial::Repeat;
    let mut rig = Rig::with(&VirtualDevicePlan::single(scene.directory()), settings);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();

    let lease = wait_for("первый кадр", || {
        match viewfinder.poll_for_vsync(Instant::now()) {
            raw_frame_stream::ViewfinderPoll::NewFrame(lease) => Some(lease),
            _ => None,
        }
    });
    let held = seen(&lease);
    let pointer = lease.hardware_buffer().as_ptr();
    let (mut signal, fence) = UnixStream::pair().expect("пара дескрипторов");
    lease.release_after_gpu_fence(GpuReleaseFence::from_sync_fd(OwnedFd::from(fence)));

    // SAFETY: буфер стенда — байты в куче, пул жив вместе с сессией; пока fence не просигналил, в него не пишут.
    let read_held = || unsafe { std::slice::from_raw_parts(pointer.as_ptr().cast::<u8>(), held.bytes.len()) }.to_vec();
    let next_pointer = |viewfinder: &raw_frame_stream::ViewfinderFrames| {
        wait_for("кадр", || match viewfinder.poll_for_vsync(Instant::now()) {
            raw_frame_stream::ViewfinderPoll::NewFrame(lease) => {
                let pointer = lease.hardware_buffer().as_ptr();
                lease.release_unused();
                Some(pointer)
            }
            _ => None,
        })
    };
    // Пять витков: пул успевает обернуться много раз.
    for _ in 0..50 {
        assert_ne!(next_pointer(&viewfinder), pointer, "занятый fence-ом буфер отдан снова");
    }
    assert_eq!(read_held(), held.bytes);

    signal.write_all(&[1]).expect("сигнал");
    let reused = (0..150).any(|_| next_pointer(&viewfinder) == pointer);
    assert!(reused, "после сигнала буфер вернулся в оборот");
}

#[test]
fn stopping_is_quick_and_every_buffer_comes_back() {
    let scene = scene("stop", plain(200));
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 5);
    let lease = wait_for("кадр на руках", || {
        match viewfinder.poll_for_vsync(Instant::now()) {
            raw_frame_stream::ViewfinderPoll::NewFrame(lease) => Some(lease),
            _ => None,
        }
    });
    let held = seen(&lease);
    let memory = std::sync::Arc::clone(&rig.memory);

    let started = Instant::now();
    let Rig {
        backend,
        primary,
        secondary,
        source,
        ..
    } = rig;
    drop(backend);
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());

    // Кадр у приложения пережил бэкенд: память жива и не переписана.
    assert!(memory.alive.load(std::sync::atomic::Ordering::SeqCst) > 0);
    assert_eq!(seen(&lease).bytes, held.bytes);
    lease.release_unused();
    drop((primary, secondary, source));
    wait_for(
        "все буферы вернулись и освобождены",
        || (memory.alive.load(std::sync::atomic::Ordering::SeqCst) == 0).then_some(()),
    );
}

#[test]
fn without_frame_memory_the_session_fails_honestly() {
    let scene = scene("no-memory", plain(4));
    let journal = scene.root.0.join("replay.jsonl");
    let source = replay_camera::open_scene_source(&VirtualDevicePlan::single(scene.directory()), config(&journal))
        .expect("сцена открывается");
    let primary = every_frame_stream();
    let secondary = every_frame_stream();
    let factory = source.backend(camera_source::SourceFrames {
        primary: primary.producer(),
        secondary: secondary.producer(),
        memory: {
            let memory = HeapMemory::default();
            memory
                .refusals_left
                .store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
            std::sync::Arc::new(memory)
        },
    });
    let mut backend = factory(camera_core::backend::BackendEventSink::new(std::sync::Arc::new(
        Events::default(),
    )))
    .expect("бэкенд");
    backend.open_device(&camera("2"), DeviceGeneration(1)).expect("камера");

    let outcome = backend.configure_session(&stream("2", 60), camera_core::backend::SessionGeneration(1));

    assert!(
        matches!(&outcome, Err(ConfigureFailure::Backend(failure)) if failure.detail.contains("видеокарты нет")),
        "{outcome:?}"
    );
}
