//! Нагрузка на настоящей сцене: темп, отставание и потери.
//! `FASTICAMERA_RAW_SCENE=<каталог сцены> cargo test -p replay-camera --test playback_real_scene -- --ignored --nocapture`
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use camera_contract::stream::ResolvedStream;
use camera_source::PlaybackState;
use playback_support::*;
use raw_frame_stream::{CameraLossBeforeFrame, ViewfinderPoll};
use raw_series::scene::SceneStream;
use replay_camera::ReplayConfig;
use replay_camera::device::VirtualDevicePlan;
use replay_camera::material::{MaterialGap, MaterialItem, SceneMaterial};

#[test]
#[ignore = "нужна настоящая сцена: переменная FASTICAMERA_RAW_SCENE"]
fn a_real_scene_plays_at_its_tempo_without_losses() {
    let directory = PathBuf::from(std::env::var_os("FASTICAMERA_RAW_SCENE").expect("FASTICAMERA_RAW_SCENE"));
    let material = SceneMaterial::open(&directory).expect("сцена открывается");
    let runs = material.runs(SceneStream::Main);
    let first = &runs.first().expect("есть отрезок").passport;
    let recorded_frames: usize = runs.iter().map(|run| run.frames().count()).sum();
    let recorded_losses: u64 = runs
        .iter()
        .flat_map(|run| &run.items)
        .map(|item| match item {
            MaterialItem::Gap(MaterialGap::CameraLost { frames }) => *frames,
            MaterialItem::Gap(_) | MaterialItem::Frame(_) => 0,
        })
        .sum();
    let scene_ns: Vec<i64> = runs
        .iter()
        .flat_map(|run| run.frames().map(|frame| frame.scene_ns))
        .collect();
    let recorded_span = Duration::from_nanos(u64::try_from(scene_ns[scene_ns.len() - 1] - scene_ns[0]).unwrap());
    let wanted = ResolvedStream {
        camera: first.camera.clone(),
        raw_format: first.raw_format,
        buffer_size: first.buffer_size,
        readout: first.readout,
        frame_rate: first.frame_rate,
    };

    // Настройки как в настольной сборке; журнал — во временной папке.
    let temporary = root("real");
    let mut settings = ReplayConfig::new(temporary.0.join("replay.jsonl"));
    // Один проход: замеряется сама сцена, без повторов.
    settings.at_end = camera_source::EndOfMaterial::HoldLastFrame;
    let mut rig = Rig::with(&VirtualDevicePlan::single(&directory), settings);
    rig.backend
        .open_device(&wanted.camera, camera_core::backend::DeviceGeneration(1))
        .expect("камера");
    let generation = rig.next_generation();
    rig.backend.configure_session(&wanted, generation).expect("сессия");
    rig.request(&auto_controls());
    let viewfinder = rig.primary.viewfinder();
    let transport = rig.source.transport().expect("управление");

    let mut arrivals = Vec::with_capacity(recorded_frames);
    let mut timestamps = Vec::with_capacity(recorded_frames);
    let mut lost = 0_u64;
    let mut worst_lag = 0.0_f64;
    let started = Instant::now();
    while arrivals.len() < recorded_frames {
        if let ViewfinderPoll::NewFrame(lease) = viewfinder.poll_for_vsync(Instant::now()) {
            arrivals.push(Instant::now());
            timestamps.push(lease.passport().sensor_timestamp.as_nanos());
            if let CameraLossBeforeFrame::Lost { frames } = lease.camera_loss_before() {
                lost += frames;
            }
            lease.release_unused();
            worst_lag = worst_lag.max(transport.status().lag_ms);
        } else {
            std::thread::sleep(Duration::from_micros(500));
        }
        assert!(
            started.elapsed() < recorded_span * 4 + Duration::from_secs(10),
            "пришло {} из {recorded_frames}",
            arrivals.len()
        );
    }
    let span = arrivals[arrivals.len() - 1] - arrivals[0];
    let late = arrivals
        .windows(2)
        .filter(|pair| pair[1] - pair[0] > Duration::from_millis(25))
        .count();
    wait_for("конец", || {
        (transport.status().state == PlaybackState::HoldingLastFrame).then_some(())
    });
    let frame_bytes = runs[0].frames().next().expect("кадр").layout.frame_bytes;
    let buffers = rig.memory.alive.load(std::sync::atomic::Ordering::SeqCst);
    let journal = rig.finish();
    let lags: Vec<f64> = lines(&journal, "frame")
        .iter()
        .map(|line| line["lag_ms"].as_f64().expect("lag"))
        .collect();
    let mut sorted = lags.clone();
    sorted.sort_by(f64::total_cmp);

    #[allow(clippy::cast_precision_loss, reason = "числа для отчёта")]
    let fps = (arrivals.len() - 1) as f64 / span.as_secs_f64();
    println!(
        "кадров {recorded_frames}, по {:.1} МБ; буферов пула {buffers}",
        frame_bytes as f64 / 1e6
    );
    println!("длительность: сцена {recorded_span:?}, подача {span:?}; темп {fps:.2} к/с");
    println!(
        "отставание мс: медиана {:.2}, p99 {:.2}, наибольшее {:.2} (на панели {worst_lag:.2}); интервалов > 25 мс: {late}",
        sorted[sorted.len() / 2],
        sorted[sorted.len() * 99 / 100],
        sorted[sorted.len() - 1]
    );
    println!("потерь камеры: в сцене {recorded_losses}, у потребителя {lost}");

    assert_eq!(lags.len(), recorded_frames);
    assert_eq!(lost, recorded_losses, "проигрыватель своих потерь не добавил");
    assert!(timestamps.windows(2).all(|pair| pair[1] > pair[0]));
    assert!(
        span <= recorded_span + Duration::from_millis(500),
        "подача отстаёт: {span:?} против {recorded_span:?}"
    );
}
