//! Дефекты, найденные ревью проигрывателя: обмен с тёплой камерой, пометки, команды панели, отказ потока, журнал.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use camera_contract::control::{CaptureIntent, FocusDistance};
use camera_contract::flash::FlashControl;
use camera_core::backend::{BackendEvent, DeviceErrorKind, DeviceGeneration, SessionGeneration};
use camera_core::backend_secondary::SecondarySupport;
use camera_core::backend_standby::{StandbySlotId, StandbySupport};
use camera_core::request_controls::{FocusPlan, RequestControls};
use camera_source::{EndOfMaterial, PlaybackState};
use playback_support::*;
use raw_frame_stream::{VideoPoolDemand, VideoQueueDemand, ViewfinderFrames, ViewfinderPacing};
use raw_series::InterruptionCause;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticFrameLayout};
use replay_camera::device::VirtualDevicePlan;

const LAYOUT: SyntheticFrameLayout = SyntheticFrameLayout::SMALL;

/// Отрезки по `frames` кадров, камеры по очереди: первая — 2 (с неё сцена начинается).
fn segments(cameras: &[&'static str], frames: u32) -> Vec<SyntheticAct> {
    let mut acts = vec![SyntheticAct::Frames(frames)];
    for camera in cameras {
        acts.push(SyntheticAct::SwitchCamera {
            camera,
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        });
        acts.push(SyntheticAct::Frames(frames));
    }
    acts
}

fn notice(rig: &Rig, key: &str) -> Option<String> {
    rig.source
        .notices()
        .snapshot()
        .into_iter()
        .find(|notice| notice.key.as_str() == key)
        .map(|notice| notice.text)
}

/// Настраивает тёплую камеру и ждёт, пока она «пойдёт».
fn warm_up(rig: &mut Rig, id: &str, fps: u32, controls: &RequestControls) -> SessionGeneration {
    let slot = StandbySlotId::new(0);
    let generation = rig.next_generation();
    let ticket = rig.next_ticket();
    {
        let StandbySupport::Available(standby) = rig.backend.standby() else {
            panic!("тёплая камера поддерживается")
        };
        standby
            .open_standby_device(slot, &camera(id), DeviceGeneration(2))
            .expect("тёплое устройство");
        standby
            .configure_standby_session(slot, &stream(id, fps), generation)
            .expect("тёплая сессия");
        standby
            .set_standby_repeating_request(slot, CaptureIntent::Preview, controls, ticket)
            .expect("тёплый запрос");
    }
    wait_for("тёплая идёт", || {
        rig.events
            .all()
            .contains(&BackendEvent::StandbyStreaming { session: generation })
            .then_some(())
    });
    generation
}

fn swap(rig: &mut Rig) {
    let StandbySupport::Available(standby) = rig.backend.standby() else {
        panic!("тёплая камера поддерживается")
    };
    standby.swap_standby_with_primary(StandbySlotId::new(0)).expect("обмен");
}

fn second_camera(rig: &mut Rig) {
    let generation = rig.next_generation();
    let ticket = rig.next_ticket();
    let SecondarySupport::Available(secondary) = rig.backend.secondary() else {
        panic!("вторая камера поддерживается")
    };
    secondary
        .open_secondary_device(&camera("1"), DeviceGeneration(2))
        .expect("вторая открылась");
    secondary
        .configure_secondary_session(&stream("1", 60), generation)
        .expect("вторая настроена");
    secondary
        .set_secondary_repeating_request(CaptureIntent::Preview, &auto_controls(), ticket)
        .expect("запрос");
}

fn first_from(viewfinder: &ViewfinderFrames, id: &str) -> Seen {
    wait_for("кадр новой камеры", || {
        take(viewfinder).filter(|frame| frame.camera == id)
    })
}

#[test]
fn a_swap_on_a_later_segment_of_the_warm_camera_keeps_its_stream() {
    let scene = scene("abab", segments(&["3", "2", "3"], 30));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 3);
    // Тёплую настраивают во время первого A (на ближайшем отрезке B), обмен — во время второго A.
    warm_up(&mut rig, "3", 60, &auto_controls());
    let _ = frames(&viewfinder, 62);

    swap(&mut rig);
    let mut after = vec![first_from(&viewfinder, "3")];
    after.extend(frames(&viewfinder, 29));

    for (offset, frame) in after.iter().enumerate() {
        assert_eq!(frame.stream, after[0].stream, "кадр {offset}: поток начат заново");
        assert_eq!(
            frame.bytes,
            LAYOUT.frame_bytes(SceneStream::Main, written[90 + offset].header.frame.sequence)
        );
    }
    // Основная сама меняла потоки на отрезках до обмена; после него идёт поток тёплой, и он последний.
    let journal = rig.finish();
    let warm_epoch = lines(&journal, "stream_began")
        .into_iter()
        .find(|line| line["role"] == "standby")
        .expect("тёплый поток начат")["epoch"]
        .clone();
    let primary_frames: Vec<_> = lines(&journal, "frame")
        .into_iter()
        .filter(|line| line["role"] == "primary")
        .collect();
    let after_swap = &primary_frames[primary_frames.len() - 30..];
    assert!(
        after_swap.iter().all(|line| line["epoch"] == warm_epoch),
        "после обмена идёт поток тёплой {warm_epoch}: {after_swap:?}"
    );
}

#[test]
fn after_a_swap_the_notices_are_about_the_new_camera() {
    let scene = scene("swap-notices", segments(&["3"], 30));
    let mut rig = Rig::new(&scene);
    assert!(rig.backend.open_device(&camera("4"), DeviceGeneration(1)).is_err());
    rig.configure("2");
    let generation = rig.next_generation();
    rig.backend
        .configure_session(&stream("2", 30), generation)
        .expect("сессия");
    let mut torch = auto_controls();
    torch.flash = FlashControl::Torch;
    rig.request(&torch);
    let _ = frames(&rig.primary.viewfinder(), 2);
    let mut focus = auto_controls();
    focus.focus = FocusPlan::Manual {
        distance: FocusDistance::from_diopters(2.0).unwrap(),
    };

    warm_up(&mut rig, "3", 60, &focus);
    assert!(notice(&rig, "request.frame_rate").is_some());
    assert!(notice(&rig, "request.torch").is_some());
    assert!(notice(&rig, "camera.4").is_some());
    assert_eq!(notice(&rig, "request.focus"), None, "о тёплой молчим");

    swap(&mut rig);

    assert_eq!(
        notice(&rig, "request.frame_rate"),
        None,
        "новая просила 60 и получила 60"
    );
    assert_eq!(notice(&rig, "request.torch"), None);
    assert_eq!(notice(&rig, "camera.4"), None);
    assert!(
        notice(&rig, "request.focus").is_some_and(|text| text.contains("2.00 дптр")),
        "{:?}",
        rig.source.notices().snapshot()
    );
}

#[test]
fn the_scene_camera_notice_goes_away_when_the_scene_comes_back() {
    let scene_back = scene("aba", segments(&["3", "2"], 6));
    let mut rig = Rig::new(&scene_back);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 7);
    assert!(notice(&rig, "scene.camera").is_some(), "сцена на камере 3");
    let _ = frames(&viewfinder, 11);
    assert_eq!(notice(&rig, "scene.camera"), None, "сцена вернулась на камеру 2");
}

#[test]
fn the_scene_camera_notice_goes_away_on_a_new_lap_and_on_reconfiguration() {
    let scene = scene("ab-notice", segments(&["3"], 6));
    let journal = scene.root.0.join("replay.jsonl");
    let mut looping = config(&journal);
    looping.at_end = EndOfMaterial::Repeat;
    let mut rig = Rig::with(&VirtualDevicePlan::single(scene.directory()), looping);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 7);
    assert!(notice(&rig, "scene.camera").is_some());
    let _ = frames(&viewfinder, 6);
    assert_eq!(notice(&rig, "scene.camera"), None, "новый виток начат камерой 2");

    let _ = frames(&viewfinder, 6);
    assert!(notice(&rig, "scene.camera").is_some());
    rig.start("2");
    assert_eq!(
        notice(&rig, "scene.camera"),
        None,
        "перенастройка вернула отрезок камеры 2"
    );
}

#[test]
fn restart_and_repeat_reach_the_second_camera_with_its_own_scene() {
    let main = scene("own-main", plain(20));
    let front = scene("own-front", plain(20));
    let written = recorded(&front.truth, SceneStream::Main);
    let plan_path = main.root.0.join("virtual-device.json");
    std::fs::write(
        &plan_path,
        serde_json::json!({
            "scene": main.directory(),
            "cameras": { "1": { "scene": front.directory(), "camera": "2" } },
        })
        .to_string(),
    )
    .unwrap();
    let plan = VirtualDevicePlan::load(&plan_path).expect("план");
    let mut rig = Rig::with(&plan, config(&main.root.0.join("replay.jsonl")));
    rig.start("2");
    second_camera(&mut rig);
    let main_view = rig.primary.viewfinder();
    let second_view = rig.secondary.viewfinder();
    let transport = rig.source.transport().expect("управление");
    // Обе камеры разбираются вместе: у основной свой конец сцены.
    let play = |what: &str, count: usize| {
        let mut second = Vec::new();
        wait_for(what, || {
            take(&main_view);
            second.extend(take(&second_view));
            (second.len() >= count).then_some(())
        });
        second
    };
    let _ = play("вторая доиграла", 20);
    wait_for("основная замерла", || {
        take(&main_view);
        (transport.status().state == PlaybackState::HoldingLastFrame).then_some(())
    });

    transport.restart();
    let again = play("вторая пошла сначала", 20);
    assert_eq!(
        again[0].bytes,
        LAYOUT.frame_bytes(SceneStream::Main, written[0].header.frame.sequence)
    );

    transport.set_end_of_material(EndOfMaterial::Repeat);
    let looped = play("вторая повторяется", 45);
    assert_eq!(looped.len(), 45);
}

/// Приложение расширяет пул посреди сцены, а видеокарта отказывает `refusals` раз: новый отрезок не начинается.
fn grow_the_pool_and_refuse(rig: &Rig, refusals: usize) {
    rig.primary
        .set_video_pool_demand(VideoPoolDemand {
            look_ahead_frames: 8,
            in_flight_frames: 4,
            queue: VideoQueueDemand::VideoDepth,
        })
        .expect("запас пула");
    rig.memory.refusals_left.store(refusals, Ordering::SeqCst);
}

#[test]
fn a_stream_that_started_after_a_failed_attempt_leaves_no_notice() {
    let scene = scene("retry", segments(&["3"], 6));
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 1);
    grow_the_pool_and_refuse(&rig, 1);

    let rest = frames(&viewfinder, 11);

    assert_eq!(rig.memory.refused.load(Ordering::SeqCst), 1, "отказ случился");
    assert_eq!(rest.len(), 11, "все кадры второго отрезка дошли");
    assert_eq!(notice(&rig, "stream.restart"), None);
}

#[test]
fn a_stream_that_cannot_start_reports_a_device_error_and_stops_trying() {
    let scene = scene("broken", segments(&["3"], 6));
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 1);
    grow_the_pool_and_refuse(&rig, usize::MAX);
    let _ = frames(&viewfinder, 5);

    let error = BackendEvent::DeviceError {
        device: DeviceGeneration(1),
        error: DeviceErrorKind::CameraDevice,
    };
    wait_for("отказ устройства", || {
        rig.events.all().contains(&error).then_some(())
    });
    // Несколько пауз подачи: без предела попытки шли бы дальше.
    std::thread::sleep(Duration::from_millis(300));

    assert_eq!(rig.memory.refused.load(Ordering::SeqCst), 3, "попытки из настроек");
    assert_eq!(rig.events.all().iter().filter(|event| **event == error).count(), 1);
    assert!(
        notice(&rig, "stream.restart").is_some_and(|text| text.contains("камера остановлена")),
        "{:?}",
        rig.source.notices().snapshot()
    );
}

#[test]
fn the_journal_names_the_time_leg_of_every_stream() {
    let scene = scene("legs", segments(&["3"], 10));
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 4);
    rig.backend.stop_repeating().expect("остановка");
    std::thread::sleep(Duration::from_millis(100));
    while take(&viewfinder).is_some() {}
    rig.request(&auto_controls());
    wait_for("конец сцены", || {
        take(&viewfinder);
        let status = rig.source.transport().expect("управление").status();
        (status.state == PlaybackState::HoldingLastFrame).then_some(())
    });

    let journal = rig.finish();
    // Отрезок, названный последней строкой `stream_began`/`leg_began`, переводит время всех кадров после неё.
    let mut leg = None;
    let mut frames_checked = 0;
    for line in &journal {
        match line["kind"].as_str() {
            Some("stream_began" | "leg_began") => {
                let named = &line["leg"];
                leg = Some((
                    named["id"].as_u64().expect("номер отрезка"),
                    named["pc_ns"].as_i64().expect("начало ПК") - named["scene_ns"].as_i64().expect("начало сцены"),
                ));
            }
            // Повтор стоп-кадра помечен сам: его сдвиг растёт с каждым разом, отрезком он не называется.
            Some("frame") if line["repeat"].is_null() => {
                let (_, offset) = leg.expect("отрезок назван раньше кадров");
                let shift = line["pc_ns"].as_i64().unwrap() - line["scene_ns"].as_i64().unwrap();
                assert_eq!(shift, offset, "{line}");
                frames_checked += 1;
            }
            _ => {}
        }
    }
    assert!(frames_checked >= 18, "проверено кадров {frames_checked}");
    assert_eq!(lines(&journal, "stream_began").len(), 2);
    assert_eq!(lines(&journal, "leg_began").len(), 1, "новый отрезок после остановки");
}

/// Фоторежим держит короткую очередь, видео расширяет её посреди того же потока.
#[test]
fn a_queue_widened_mid_stream_keeps_the_last_frame_of_a_segment() {
    let scene = scene("widened", segments(&["3"], 6));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    let viewfinder = rig.primary.viewfinder();
    viewfinder.set_pacing(ViewfinderPacing::LatestWins);
    rig.start("2");
    let mut seen = frames(&viewfinder, 1);
    viewfinder.set_pacing(ViewfinderPacing::EveryFrame);

    // Потребитель медленнее сцены: в очереди всё время есть кадр, в том числе на стыке отрезков.
    while seen.len() < written.len() {
        std::thread::sleep(Duration::from_millis(40));
        seen.push(wait_for("следующий кадр", || take(&viewfinder)));
    }

    for (frame, original) in seen.iter().zip(&written) {
        assert_eq!(
            frame.bytes,
            LAYOUT.frame_bytes(SceneStream::Main, original.header.frame.sequence)
        );
    }
}
