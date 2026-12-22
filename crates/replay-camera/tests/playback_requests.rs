//! Просьбы приложения: сверка с записанным, отказы, смена камеры, тёплая и вторая камера.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;

use std::time::{Duration, Instant};

use camera_contract::availability::CameraUnavailableReason;
use camera_contract::control::{CaptureIntent, ExposureTime, FocusDistance, Iso};
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::flash::{FlashControl, FlashShotId};
use camera_contract::three_a::{BracketExposure, BurstId, ExposureBracket, PointRequestId};
use camera_core::backend::{BackendEvent, DeviceGeneration, FlashStillSupport, OpenFailure, RequestFailure};
use camera_core::backend_secondary::SecondarySupport;
use camera_core::backend_standby::{StandbySlotId, StandbySupport, StandbySwapFailure};
use camera_core::request_controls::{AfTrigger, ExposurePlan, FocusPlan};
use camera_source::{NoticeKind, PlaybackState};
use playback_support::*;
use raw_series::InterruptionCause;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticFrameLayout};
use replay_camera::device::VirtualDevicePlan;

const LAYOUT: SyntheticFrameLayout = SyntheticFrameLayout::SMALL;

fn notice_keys(rig: &Rig) -> Vec<String> {
    rig.source
        .notices()
        .snapshot()
        .iter()
        .map(|notice| notice.key.as_str().to_owned())
        .collect()
}

fn notice_text(rig: &Rig, key: &str) -> Option<String> {
    rig.source
        .notices()
        .snapshot()
        .iter()
        .find(|notice| notice.key.as_str() == key)
        .map(|notice| notice.text.clone())
}

#[test]
fn one_shot_requests_are_refused_at_once() {
    let scene = scene("one-shots", plain(60));
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let _ = frames(&rig.primary.viewfinder(), 1);
    let bracket = ExposureBracket::new(
        vec![BracketExposure {
            exposure_time: ExposureTime::new(Duration::from_millis(1)).unwrap(),
            iso: Iso::new(100).unwrap(),
        }],
        8,
    )
    .unwrap();
    let controls = auto_controls();
    let started = Instant::now();

    let tap = rig
        .backend
        .submit_focus_trigger(CaptureIntent::Preview, &controls, AfTrigger::Start, PointRequestId(1));
    let burst = rig
        .backend
        .submit_bracket(CaptureIntent::Preview, &controls, &bracket, BurstId(1));
    let support = rig.backend.flash_still_support();
    let flash = rig
        .backend
        .submit_flash_still(CaptureIntent::Preview, &controls, FlashShotId(1));
    let cancel =
        rig.backend
            .submit_focus_trigger(CaptureIntent::Preview, &controls, AfTrigger::Cancel, PointRequestId(1));

    assert!(
        started.elapsed() < Duration::from_millis(100),
        "{:?}",
        started.elapsed()
    );
    assert!(matches!(tap, Err(RequestFailure::Backend(_))), "{tap:?}");
    assert!(matches!(burst, Err(RequestFailure::Backend(_))), "{burst:?}");
    assert!(matches!(support, FlashStillSupport::Refused { .. }), "{support:?}");
    assert!(matches!(flash, Err(RequestFailure::Backend(_))), "{flash:?}");
    assert_eq!(cancel, Ok(()));
    let keys = notice_keys(&rig);
    for key in ["one_shot.focus", "one_shot.burst", "one_shot.flash"] {
        assert!(keys.iter().any(|found| found == key), "{keys:?}");
    }
    // Отказы поток не остановили.
    let _ = frames(&rig.primary.viewfinder(), 5);
    let journal = rig.finish();
    let one_shots = lines(&journal, "one_shot");
    assert_eq!(one_shots.len(), 5);
    assert_eq!(one_shots.iter().filter(|line| line["outcome"] == "refused").count(), 4);
}

#[test]
fn what_the_scene_cannot_do_is_named_and_the_name_goes_away() {
    let scene = scene("notices", plain(60));
    let mut rig = Rig::new(&scene);
    rig.configure("2");
    // Перенастройка на 30 к/с: в сцене 60.
    let generation = rig.next_generation();
    let configured = rig
        .backend
        .configure_session(&stream("2", 30), generation)
        .expect("сессия");
    assert_eq!(configured.stream, stream("2", 30), "движок получает то, что просил");
    assert_eq!(
        notice_text(&rig, "request.frame_rate").as_deref(),
        Some("не исполнено: просили 30 к/с, в сцене 60")
    );

    let mut controls = auto_controls();
    controls.flash = FlashControl::Torch;
    controls.focus = FocusPlan::Manual {
        distance: FocusDistance::from_diopters(2.0).unwrap(),
    };
    controls.exposure = ExposurePlan::Sensor {
        exposure_time: ExposureTime::new(Duration::from_millis(2)).unwrap(),
        iso: Iso::new(100).unwrap(),
    };
    controls.exposure_stamp = ExposureStamp::Explicit;
    rig.request(&controls);

    assert_eq!(
        notice_text(&rig, "request.focus").as_deref(),
        Some("не исполнено: ручной фокус 2.00 дптр, в сцене 0.73")
    );
    assert_eq!(
        notice_text(&rig, "request.exposure").as_deref(),
        Some("не исполнено: ручная экспозиция 2.00 мс ISO 100, в сцене 8.33 мс ISO 400")
    );
    assert!(notice_text(&rig, "request.torch").is_some());
    assert!(
        rig.source
            .notices()
            .snapshot()
            .iter()
            .filter(|notice| notice.key.as_str().starts_with("request."))
            .all(|notice| notice.kind == NoticeKind::NotFulfilled)
    );

    // Запрос нашей автоэкспозиции — не пометка, только журнал; исполнимое снимает прежние.
    let mut automatic = auto_controls();
    automatic.exposure = ExposurePlan::Sensor {
        exposure_time: ExposureTime::new(Duration::from_millis(3)).unwrap(),
        iso: Iso::new(200).unwrap(),
    };
    rig.request(&automatic);
    let keys = notice_keys(&rig);
    assert!(
        !keys
            .iter()
            .any(|key| ["request.focus", "request.torch", "request.exposure"].contains(&key.as_str())),
        "{keys:?}"
    );

    let journal = rig.finish();
    let requests = lines(&journal, "request");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["verdict"], "not_fulfilled");
    assert_eq!(requests[0]["engine_ticket"], 1);
    assert_eq!(requests[0]["recorded"]["iso"], 400);
    assert_eq!(requests[0]["asked"]["flash"], "torch");
    assert_eq!(requests[1]["verdict"], "fulfilled");
}

#[test]
fn a_camera_without_a_recording_does_not_open_and_a_recorded_one_plays_its_own_frames() {
    let acts = vec![
        SyntheticAct::Frames(10),
        SyntheticAct::SwitchCamera {
            camera: "3",
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        },
        SyntheticAct::Frames(10),
    ];
    let scene = scene("lenses", acts);
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 2);

    let refused = rig.backend.open_device(&camera("4"), DeviceGeneration(2));
    assert_eq!(
        refused,
        Err(OpenFailure::Unavailable {
            reason: CameraUnavailableReason::CameraNotPresent
        })
    );
    assert!(notice_keys(&rig).iter().any(|key| key == "camera.4"));

    // Откат на прежнюю камеру, затем переход на записанную.
    rig.start("2");
    assert_eq!(frames(&viewfinder, 1)[0].camera, "2");
    rig.start("3");
    let third = frames(&viewfinder, 3);
    for (offset, frame) in third.iter().enumerate() {
        assert_eq!(frame.camera, "3");
        assert_eq!(
            frame.bytes,
            LAYOUT.frame_bytes(SceneStream::Main, written[10 + offset].header.frame.sequence)
        );
    }
}

#[test]
fn a_camera_switch_recorded_in_the_scene_happens_by_itself() {
    let acts = vec![
        SyntheticAct::Frames(6),
        SyntheticAct::SwitchCamera {
            camera: "3",
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        },
        SyntheticAct::Frames(6),
    ];
    let scene = scene("self-switch", acts);
    let mut rig = Rig::new(&scene);
    rig.start("2");

    let seen = frames(&rig.primary.viewfinder(), 12);

    assert!(
        seen.iter().all(|frame| frame.camera == "2"),
        "паспорт называет камеру движка"
    );
    assert_ne!(seen[5].stream, seen[6].stream, "смена отрезка — новый поток");
    assert!(seen[6].timestamp_ns > seen[5].timestamp_ns);
    assert!(
        notice_text(&rig, "scene.camera").is_some_and(|text| text.contains("камеру 3")),
        "{:?}",
        rig.source.notices().snapshot()
    );
}

#[test]
fn stopped_application_gets_no_frames_and_continues_from_the_same_place() {
    let scene = scene("stopped", plain(60));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = rig.source.transport().expect("управление");
    let mut seen = frames(&viewfinder, 5);

    rig.backend.stop_repeating().expect("остановка");
    while let Some(frame) = take(&viewfinder) {
        seen.push(frame);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(take(&viewfinder).is_none(), "без запроса кадров нет");
    assert_eq!(transport.status().state, PlaybackState::StoppedByApplication);

    rig.request(&auto_controls());
    seen.extend(frames(&viewfinder, 5));
    for (frame, original) in seen.iter().zip(&written) {
        assert_eq!(
            frame.bytes,
            LAYOUT.frame_bytes(SceneStream::Main, original.header.frame.sequence)
        );
    }
}

#[test]
fn the_warm_camera_streams_silently_and_takes_over() {
    let acts = vec![
        SyntheticAct::Frames(30),
        SyntheticAct::SwitchCamera {
            camera: "3",
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        },
        SyntheticAct::Frames(30),
    ];
    let scene = scene("standby", acts);
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let _ = frames(&viewfinder, 3);
    let slot = StandbySlotId::new(0);
    let warm_generation = rig.next_generation();
    let ticket = rig.next_ticket();
    {
        let StandbySupport::Available(standby) = rig.backend.standby() else {
            panic!("тёплая камера поддерживается")
        };
        assert_eq!(standby.capacity(), 1);
        assert_eq!(
            standby.swap_standby_with_primary(slot),
            Err(StandbySwapFailure::StandbyNotStreaming)
        );
        standby
            .open_standby_device(slot, &camera("3"), DeviceGeneration(2))
            .expect("тёплое устройство");
        standby
            .configure_standby_session(slot, &stream("3", 60), warm_generation)
            .expect("тёплая сессия");
        standby
            .set_standby_repeating_request(slot, CaptureIntent::Preview, &auto_controls(), ticket)
            .expect("тёплый запрос");
    }
    wait_for("тёплая идёт", || {
        rig.events
            .all()
            .iter()
            .any(|event| {
                *event
                    == BackendEvent::StandbyStreaming {
                        session: warm_generation,
                    }
            })
            .then_some(())
    });
    assert!(
        frames(&viewfinder, 3).iter().all(|frame| frame.camera == "2"),
        "тёплую на экране не видно"
    );

    {
        let StandbySupport::Available(standby) = rig.backend.standby() else {
            panic!("тёплая камера поддерживается")
        };
        standby.swap_standby_with_primary(slot).expect("обмен");
    }
    let after = wait_for("кадр новой камеры", || {
        take(&viewfinder).filter(|frame| frame.camera == "3")
    });
    assert_eq!(
        after.bytes,
        LAYOUT.frame_bytes(SceneStream::Main, written[30].header.frame.sequence)
    );
    let next = frames(&viewfinder, 2);
    assert!(next.iter().all(|frame| frame.camera == "3"));
    let standby_events = rig
        .events
        .all()
        .iter()
        .filter(|event| matches!(event, BackendEvent::StandbyStreaming { .. }))
        .count();
    assert_eq!(standby_events, 1);
}

#[test]
fn two_cameras_recorded_together_play_in_pairs() {
    let acts = vec![
        SyntheticAct::Frames(2),
        SyntheticAct::OpenSecondary,
        SyntheticAct::Frames(30),
    ];
    let scene = scene("dual", acts);
    let mut rig = Rig::new(&scene);
    rig.start("2");
    let generation = rig.next_generation();
    let ticket = rig.next_ticket();
    {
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
    let main_view = rig.primary.viewfinder();
    let second_view = rig.secondary.viewfinder();
    let transport = rig.source.transport().expect("управление");
    let mut main = Vec::new();
    let mut second = Vec::new();
    wait_for("конец сцены", || {
        main.extend(take(&main_view));
        second.extend(take(&second_view));
        // Конец без повтора — стоп-кадр обеих камер: кадры идут и после тридцать второго.
        (main.len() >= 40 && transport.status().state == PlaybackState::HoldingLastFrame).then_some(())
    });
    let until = Instant::now() + Duration::from_millis(100);
    while Instant::now() < until {
        main.extend(take(&main_view));
        second.extend(take(&second_view));
        std::thread::sleep(Duration::from_micros(500));
    }

    assert!(second.len() >= 24, "вторых кадров {}", second.len());
    let half_period = 16_666_667 / 2;
    for frame in &second {
        assert_eq!(frame.camera, "1");
        let nearest = main
            .iter()
            .map(|primary| (frame.timestamp_ns - primary.timestamp_ns).abs())
            .min()
            .expect("кадры основной есть");
        assert!(nearest <= half_period, "пара разошлась на {nearest} нс");
    }
    let streaming = rig
        .events
        .all()
        .iter()
        .filter(|event| **event == BackendEvent::SecondaryStreaming { session: generation })
        .count();
    assert_eq!(streaming, 1);
}

#[test]
fn a_substituted_scene_plays_for_its_camera_as_the_second_one() {
    let main = scene("substitute-main", plain(120));
    let front = scene("substitute-front", plain(120));
    let journal = main.root.0.join("replay.jsonl");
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
    let mut rig = Rig::with(&plan, config(&journal));
    rig.start("2");
    let generation = rig.next_generation();
    let ticket = rig.next_ticket();
    {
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
    let main_view = rig.primary.viewfinder();
    let second_view = rig.secondary.viewfinder();
    let mut primary = Vec::new();
    let mut second = Vec::new();
    wait_for("по десять кадров", || {
        primary.extend(take(&main_view));
        second.extend(take(&second_view));
        (primary.len() >= 12 && second.len() >= 10).then_some(())
    });

    // Кадры подменённой камеры идут в фазе основной.
    for frame in &second[2..10] {
        assert_eq!(frame.camera, "1");
        let phase = (frame.timestamp_ns - primary[0].timestamp_ns).rem_euclid(16_666_667);
        assert!(phase.min(16_666_667 - phase) <= 1_000, "сдвиг фазы {phase} нс");
    }
}
