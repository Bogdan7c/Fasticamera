//! Настоящие сцены с телефона: каталог, библиотека и чтение кадра. Только по просьбе:
//! `FASTICAMERA_RAW_SCENES=<папка сцен> cargo test -p replay-camera --test device_real_scenes -- --ignored --nocapture`.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::time::Instant;

use raw_series::scene::SceneStream;
use replay_camera::device::{VirtualDevice, VirtualDevicePlan};
use replay_camera::library::list_scenes;

#[test]
#[ignore = "нужны настоящие сцены: переменная FASTICAMERA_RAW_SCENES"]
fn real_scenes_make_a_sensible_device() {
    let root = PathBuf::from(std::env::var("FASTICAMERA_RAW_SCENES").expect("FASTICAMERA_RAW_SCENES"));
    let started = Instant::now();
    let entries = list_scenes(&root).expect("папка читается");
    println!("список {} сцен за {:?}", entries.len(), started.elapsed());
    assert!(!entries.is_empty());
    for entry in entries {
        let card = entry.scene.expect("настоящая сцена читается");
        println!("{card:?}");
        let started = Instant::now();
        let device = VirtualDevice::resolve(&VirtualDevicePlan::single(&entry.directory)).expect("устройство");
        println!("  открыта за {:?}", started.elapsed());
        println!("  устройство {:?}", device.primary().device());
        println!("  проблемы {:?}", device.problems());
        for descriptor in device.catalog() {
            let capabilities = &descriptor.capabilities;
            println!(
                "  камера {}: {:?}, фокусные {:?}, поворот {:?}, RAW {:?}",
                descriptor.id,
                capabilities.facing,
                capabilities.optics.focal_lengths_mm,
                capabilities.sensor_orientation,
                capabilities
                    .raw_streams
                    .iter()
                    .map(|option| (option.format, option.size.width, option.size.height))
                    .collect::<Vec<_>>()
            );
            assert!(!capabilities.optics.focal_lengths_mm.is_empty());
            assert!(!capabilities.raw_streams.is_empty());
        }
        let runs = device.primary().runs(SceneStream::Main);
        let frames: usize = runs.iter().map(|run| run.frames().count()).sum();
        println!("  отрезков {}, кадров {frames}", runs.len());
        assert_eq!(
            frames as u64, card.frames,
            "материал и карточка считают одни и те же кадры"
        );
        for run in runs {
            assert!(device.binding(&run.camera).is_some());
            let frame = run.frames().next().expect("кадр есть");
            let mut bytes = vec![0; frame.layout.frame_bytes];
            frame.bytes.read_into(&mut bytes).expect("сумма кадра сходится");
            println!("  {:?}, первый кадр scene_ns={}", frame.layout, frame.scene_ns);
        }
    }
}
