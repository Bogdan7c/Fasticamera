//! Зеркало снимка фронтальной камеры (решения 115, 352) на настоящем бэкенде (RADV, headless, полная validation):
//! кадр фронтальной камеры снимается дважды с одного показа — как есть (`AsSensor`) и зеркально
//! (`FrontLikePreview`) — на несимметричной сцене. Зеркальный снимок обязан быть РАВЕН CPU-перевороту незеркального
//! по оси, которую выбирает поворот снимка (X при 0°/180°, Y при 90°/270°); задняя камера с той же политикой не
//! зеркалится. Это цепочка «план → факты → ось → GPU → картинка», а не отдельные звенья.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod continuity_rig;
mod still_rig;
mod support;
mod vulkan_support;

use std::sync::atomic::Ordering;

use camera_contract::geometry::PixelSize;
use continuity_rig::{MAIN as BACK, SIZE_A, finish, passport};
use render_loop::config::StillDevelopConfig;
use shell_contract::orientation::DeviceOrientation;
use still_contract::develop::DevelopEvent;
use still_contract::mirror::{MirrorState, PixelFlip, StillMirror};
use still_contract::plan::StillOutputs;
use still_contract::shot::{Rgba8Image, StillFrameFacts, StillRotation};
use still_rig::{FRONT, JPEG, StillBench, offer_readback, plan, press_during, setup_with_passport};

/// Результат снимка: факты и картинка.
type Shot = (StillFrameFacts, Rgba8Image);

/// Два снимка ОДНОГО нажатия (разные политики): начинаются до того, как стенд двинет кадры дальше, поэтому оба берут
/// один и тот же показанный кадр. Возвращает снимки в порядке `policies`.
fn develop_pair(bench: &mut StillBench, policies: [StillMirror; 2], orientation: DeviceOrientation) -> [Shot; 2] {
    let sinks: Vec<_> = policies
        .iter()
        .enumerate()
        .map(|(index, mirror)| {
            let mut still_plan = plan(
                index as u64 + 1,
                press_during(3),
                StillOutputs {
                    mirror: *mirror,
                    ..JPEG
                },
            );
            still_plan.orientation = orientation;
            bench.begin(still_plan)
        })
        .collect();
    assert!(
        bench.frames_until(30, || sinks.iter().all(|sink| sink.has_secured())),
        "Secured не пришёл"
    );
    for id in 1..=2 {
        offer_readback(bench, id);
    }
    assert!(
        bench.frames_until(60, || sinks.iter().all(|sink| sink.finals() == 1)),
        "итог не пришёл"
    );
    let shot = |sink: &std::sync::Arc<still_rig::Sink>| -> Shot {
        let events = sink.events();
        let facts = match events.first() {
            Some(DevelopEvent::Secured { facts, .. }) => (**facts).clone(),
            other => panic!("первым событием должен быть Secured: {other:?}"),
        };
        let image = match events.last() {
            Some(DevelopEvent::PrimaryReadback { image, .. }) => image.clone(),
            other => panic!("итог должен быть PrimaryReadback: {other:?}"),
        };
        (facts, image)
    };
    [shot(&sinks[0]), shot(&sinks[1])]
}

fn flipped_on_cpu(image: &Rgba8Image, flip: PixelFlip) -> Vec<u8> {
    let PixelSize { width, height } = image.size();
    let (width, height) = (width as usize, height as usize);
    let rgba = image.rgba_bytes();
    let mut out = vec![0_u8; rgba.len()];
    for y in 0..height {
        for x in 0..width {
            let (sx, sy) = match flip {
                PixelFlip::None => (x, y),
                PixelFlip::AlongX => (width - 1 - x, y),
                PixelFlip::AlongY => (x, height - 1 - y),
            };
            out[(y * width + x) * 4..][..4].copy_from_slice(&rgba[(sy * width + sx) * 4..][..4]);
        }
    }
    out
}

fn bench_for(camera: &str) -> Option<StillBench> {
    let mut bench = setup_with_passport(StillDevelopConfig::default(), 12, passport(camera, SIZE_A))?;
    // Несимметричная сцена (диагональный градиент): без неё переворот равномерного кадра ничего не меняет.
    bench.rig.asymmetric.store(true, Ordering::Relaxed);
    bench.frames(10);
    bench.inject_timings();
    Some(bench)
}

#[test]
fn front_still_with_the_preview_policy_equals_the_cpu_flip_of_the_plain_still_for_rotations_0_and_90() {
    // Портрет фронтальной камеры даёт 90° (ось Y), LandscapeRight — 0° (ось X): обе оси через весь путь.
    for (orientation, rotation, flip) in [
        (
            DeviceOrientation::Portrait,
            StillRotation::Clockwise90,
            PixelFlip::AlongY,
        ),
        (
            DeviceOrientation::LandscapeRight,
            StillRotation::None,
            PixelFlip::AlongX,
        ),
    ] {
        let Some(mut bench) = bench_for(FRONT) else {
            return;
        };
        let [(plain_facts, plain), (mirrored_facts, mirrored)] = develop_pair(
            &mut bench,
            [StillMirror::AsSensor, StillMirror::FrontLikePreview],
            orientation,
        );
        assert_eq!(plain_facts.rotation, rotation);
        assert_eq!(mirrored_facts.rotation, rotation);
        assert_eq!(plain_facts.mirror, MirrorState::NotMirrored);
        assert_eq!(mirrored_facts.mirror, MirrorState::MirroredLikePreview);
        assert_eq!(
            plain_facts.sensor_timestamp, mirrored_facts.sensor_timestamp,
            "оба снимка — один и тот же кадр"
        );
        assert_ne!(
            plain.rgba_bytes(),
            mirrored.rgba_bytes(),
            "{rotation:?}: зеркало изменило картинку"
        );
        assert_eq!(
            mirrored.rgba_bytes(),
            flipped_on_cpu(&plain, flip).as_slice(),
            "{rotation:?}: зеркальный снимок = CPU-переворот по {flip:?}"
        );
        sink_cleanup(&mut bench);
    }
}

#[test]
fn back_camera_with_the_preview_policy_gives_the_same_picture_as_as_sensor() {
    let Some(mut bench) = bench_for(BACK) else {
        return;
    };
    let [(_, plain), (facts, requested)] = develop_pair(
        &mut bench,
        [StillMirror::AsSensor, StillMirror::FrontLikePreview],
        DeviceOrientation::Portrait,
    );
    assert_eq!(facts.mirror, MirrorState::NotMirrored);
    assert_eq!(
        requested.rgba_bytes(),
        plain.rgba_bytes(),
        "задняя камера не зеркалится"
    );
    sink_cleanup(&mut bench);
}

fn sink_cleanup(bench: &mut StillBench) {
    finish(&mut bench.rig, &[bench.epoch]);
}
