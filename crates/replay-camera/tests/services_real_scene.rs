//! Службы на настоящей сцене с телефона (сцена только читается).
//!
//! `FASTICAMERA_RAW_SCENE=<каталог сцены> cargo test -p replay-camera --test services_real_scene -- --ignored --nocapture`
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::panic, reason = "тесты: отказ роняет тест с причиной")]

mod services_support;

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_source::{NoticeBoard, SourceEventListener};
use raw_series::scene::{AudioLine, SceneReader, SensorKind, SensorLine};
use replay_camera::timeline::{PlaybackTimeline, SceneName};
use services_support::{Events, first_frame_ns, open, scene_time};
use shell_contract::audio_capture::AudioCaptureSpec;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{GyroRequest, SensorRate};

const PLAY_NS: i64 = 15_000_000_000;

#[test]
#[ignore = "нужна настоящая сцена: переменная FASTICAMERA_RAW_SCENE"]
fn services_play_a_real_scene() {
    let Some(directory) = std::env::var_os("FASTICAMERA_RAW_SCENE").map(PathBuf::from) else {
        panic!("задайте FASTICAMERA_RAW_SCENE");
    };
    let timeline = PlaybackTimeline::default();
    let notices = NoticeBoard::default();
    let name = SceneName(Arc::from("real"));
    let first = first_frame_ns(&directory);
    let time = scene_time(first);
    let opening = Instant::now();
    let replay = open(&name, &directory, &timeline, &notices, &time);
    println!("открытие служб: {:?}", opening.elapsed());
    let services = replay.services();
    let gyro = services
        .motion
        .as_ref()
        .expect("движение")
        .start_gyro(GyroRequest {
            rate: SensorRate::new(NonZeroU32::new(400).expect("частота")),
            retained: Duration::from_secs(30),
        })
        .expect("гироскоп");
    let _orientation = services
        .motion
        .as_ref()
        .expect("движение")
        .start_orientation()
        .expect("ориентация");
    let events = Arc::new(Events::default());
    replay.start_events(Arc::clone(&events) as Arc<dyn SourceEventListener>);
    let mut stream = services
        .audio
        .expect("звук")
        .open_stream(&AudioCaptureSpec::default())
        .expect("поток звука");
    let leg = timeline.begin_leg(name, first, time.boottime_ns());

    let reader = SceneReader::open(&directory).expect("сцена");
    let audio = reader.audio().expect("звук");
    let recorded: Vec<_> = audio
        .lines()
        .filter_map(|line| match line.expect("индекс") {
            AudioLine::Block(block) => Some(block),
            _ => None,
        })
        .collect();

    let until = leg.pc_start_ns + PLAY_NS;
    let (mut buffer, mut chunks, mut worst_lag_ns) = (Vec::new(), Vec::new(), 0);
    while time.boottime_ns() < until {
        let status = stream.read_chunk(&mut buffer).expect("чтение");
        chunks.push((status.timestamp_boottime_ns, status.frames_read, buffer.clone()));
        if let Some(latest) = gyro.ring().latest() {
            worst_lag_ns = worst_lag_ns.max(time.boottime_ns() - latest.time.as_nanos());
        }
    }

    // Гироскоп: всё записанное за первые 14 секунд дошло.
    let id = reader.sensor_with_kind(SensorKind::Gyroscope).expect("гироскоп сцены");
    let expected: Vec<i64> = reader
        .sensor_lines(id)
        .expect("строки")
        .filter_map(|line| match line.expect("строка") {
            SensorLine::Sample(sample) => Some(sample.time.as_nanos()),
            SensorLine::Lost(_) => None,
        })
        .filter(|time| *time >= first && *time <= first + PLAY_NS - 1_000_000_000)
        .collect();
    let got = gyro
        .ring()
        .samples_between(BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(i64::MAX));
    let missing = expected
        .iter()
        .filter(|time| !got.iter().any(|sample| sample.time.as_nanos() == leg.to_pc(**time)))
        .count();
    println!(
        "гироскоп: ждали {}, не дошло {missing}, всего в кольце {}, худший возраст свежего отсчёта {:.1} мс",
        expected.len(),
        got.len(),
        worst_lag_ns as f64 / 1e6
    );
    assert_eq!(missing, 0);

    let in_window: Vec<_> = recorded
        .iter()
        .filter(|block| {
            let time = block.time.as_nanos();
            time >= first && time <= first + PLAY_NS - 1_000_000_000
        })
        .collect();
    let mut exact = 0;
    for block in &in_window {
        let bytes = audio.read_block(block).expect("байты");
        exact += usize::from(
            chunks
                .iter()
                .any(|(pc, _, sound)| *pc == leg.to_pc(block.time.as_nanos()) && *sound == bytes),
        );
    }
    let silent_inside: u64 = chunks
        .iter()
        .filter(|(pc, _, _)| *pc > leg.to_pc(first) + 50_000_000 && *pc < until - 1_000_000_000)
        .filter(|(pc, _, _)| !recorded.iter().any(|block| leg.to_pc(block.time.as_nanos()) == *pc))
        .map(|(_, frames, _)| u64::from(*frames))
        .sum();
    let total: u64 = chunks.iter().map(|(_, frames, _)| u64::from(*frames)).sum();
    println!(
        "звук: блоков в окне {}, на местах побитово {exact}; кадров всего {total}, по часам {}; тишины внутри {silent_inside}",
        in_window.len(),
        PLAY_NS as u64 * 48 / 1_000_000,
    );
    assert_eq!(exact, in_window.len());
    println!("события: {:?}", events.0.lock().expect("события"));
    println!("пометки: {:?}", notices.snapshot());
}
