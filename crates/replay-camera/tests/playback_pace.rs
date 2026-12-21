//! Темп при медленном диске: параллельное чтение, пометка об отставании, догон, новый виток с нуля, остановка.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod playback_support;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use camera_source::EndOfMaterial;
use playback_support::*;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticFrame, SyntheticFrameLayout};
use replay_camera::ReplayConfig;
use replay_camera::device::VirtualDevicePlan;

const LAYOUT: SyntheticFrameLayout = SyntheticFrameLayout::SMALL;
/// Период кадра синтетической сцены.
const PERIOD: Duration = Duration::from_nanos(16_666_667);

fn rig(scene: &Scene, adjust: impl FnOnce(&mut ReplayConfig)) -> Rig {
    let mut settings = config(&scene.root.0.join("replay.jsonl"));
    adjust(&mut settings);
    Rig::with(&VirtualDevicePlan::single(scene.directory()), settings)
}

fn slow_disk(rig: &Rig, delay_ms: u64) {
    rig.memory.disk.delay_ms.store(delay_ms, Ordering::SeqCst);
}

fn lag_notice(rig: &Rig) -> Option<String> {
    rig.source
        .notices()
        .snapshot()
        .into_iter()
        .find(|notice| notice.key.as_str() == "pace.lag")
        .map(|notice| notice.text)
}

fn assert_all_frames(seen: &[Seen], written: &[SyntheticFrame]) {
    assert_eq!(seen.len(), written.len());
    for (frame, original) in seen.iter().zip(written) {
        assert_eq!(
            frame.bytes,
            LAYOUT.frame_bytes(SceneStream::Main, original.header.frame.sequence)
        );
    }
}

/// На сколько интервалы меток отличаются от интервалов сцены; нули не возвращаются.
fn jumps(seen: &[Seen], written: &[SyntheticFrame]) -> Vec<i64> {
    seen.windows(2)
        .zip(written.windows(2))
        .map(|(got, original)| {
            (got[1].timestamp_ns - got[0].timestamp_ns)
                - (original[1].header.frame.sensor_timestamp.as_nanos()
                    - original[0].header.frame.sensor_timestamp.as_nanos())
        })
        .filter(|difference| *difference != 0)
        .collect()
}

#[test]
fn several_reads_run_at_once_and_keep_the_order() {
    let scene = scene("parallel", plain(90));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = rig(&scene, |_| {});
    // Чтение длиной в два с половиной периода: по одному кадру сцена на 1,5 с шла бы 3,6 с.
    slow_disk(&rig, 40);
    rig.start("2");
    let started = Instant::now();

    let seen = frames(&rig.primary.viewfinder(), 90);

    let took = started.elapsed();
    assert_all_frames(&seen, &written);
    assert!(rig.memory.disk.most_at_once.load(Ordering::SeqCst) >= 3);
    assert!(took < Duration::from_millis(2_300), "подача шла {took:?}");
    assert_eq!(lag_notice(&rig), None);
}

#[test]
fn a_slow_disk_is_named_and_a_fast_consumer_gets_the_backlog_at_once() {
    let scene = scene("slow-disk", plain(180));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = rig(&scene, |settings| settings.reader_threads = 1);
    slow_disk(&rig, 30);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let started = Instant::now();
    let mut seen = Vec::new();
    wait_for("пометка об отставании", || {
        seen.extend(take(&viewfinder));
        lag_notice(&rig).filter(|text| text.starts_with("отстаёт на ") && text.ends_with("диск/ПК не успевает"))
    });
    slow_disk(&rig, 0);

    wait_for("все кадры", || {
        seen.extend(take(&viewfinder));
        (seen.len() == written.len()).then_some(())
    });

    // Набранное отдано подряд: всё вместе заняло не дольше самой сцены с запасом.
    assert!(
        started.elapsed() < Duration::from_millis(3_600),
        "{:?}",
        started.elapsed()
    );
    assert_all_frames(&seen, &written);
    assert_eq!(jumps(&seen, &written), [] as [i64; 0], "метки не сдвигались");
    assert_eq!(lag_notice(&rig), None);
    let journal = rig.finish();
    assert!(lines(&journal, "notice").iter().any(|line| line["key"] == "pace.lag"));
    assert!(
        lines(&journal, "notice_cleared")
            .iter()
            .any(|line| line["key"] == "pace.lag")
    );
}

#[test]
fn a_lag_standing_at_the_end_of_a_lap_is_gone_on_the_next_one() {
    let scene = scene("lap-lag", plain(150));
    let written = recorded(&scene.truth, SceneStream::Main);
    let mut rig = rig(&scene, |settings| {
        settings.reader_threads = 1;
        settings.at_end = EndOfMaterial::Repeat;
    });
    slow_disk(&rig, 30);
    rig.start("2");
    let viewfinder = rig.primary.viewfinder();
    let transport = rig.source.transport().expect("управление");
    // Приложение берёт ровно в темпе сцены: набранное отставание догнать нечем, оно стоит до конца витка.
    let start = Instant::now();
    let mut tick = 0;
    let mut seen = Vec::new();
    let mut named = false;
    while seen.len() < written.len() + 20 {
        tick += 1;
        std::thread::sleep((PERIOD * tick).saturating_sub(start.elapsed()));
        seen.extend(take(&viewfinder));
        if !named && lag_notice(&rig).is_some() && transport.status().lag_ms > 300.0 {
            named = true;
            slow_disk(&rig, 0);
        }
        assert!(tick < 900, "пришло {} кадров", seen.len());
    }

    assert!(named, "пометка об отставании стояла");
    assert_all_frames(&seen[..written.len()], &written);
    assert_eq!(
        jumps(&seen[..written.len()], &written),
        [] as [i64; 0],
        "метки внутри потока не сдвигаются"
    );
    assert_eq!(lag_notice(&rig), None);
    let journal = rig.finish();
    let lags = |lap: u64| -> Vec<f64> {
        lines(&journal, "frame")
            .iter()
            .filter(|line| line["lap"] == lap)
            .map(|line| line["lag_ms"].as_f64().unwrap())
            .collect()
    };
    let first = lags(1);
    assert!(
        first[first.len() - 20..].iter().all(|lag| *lag > 200.0),
        "на первом витке отставание стояло: {first:?}"
    );
    let second = lags(2);
    assert!(
        second.len() >= 20 && second.iter().all(|lag| *lag < 20.0),
        "виток 2 с нуля: {second:?}"
    );
    assert!(
        lines(&journal, "notice_cleared")
            .iter()
            .any(|line| line["key"] == "pace.lag")
    );
}

#[test]
fn stopping_waits_no_longer_than_the_read_in_progress() {
    let scene = scene("stop-slow", plain(60));
    let mut rig = rig(&scene, |settings| settings.reader_threads = 2);
    slow_disk(&rig, 400);
    rig.start("2");
    wait_for("чтения идут", || {
        (rig.memory.disk.most_at_once.load(Ordering::SeqCst) == 2).then_some(())
    });

    let started = Instant::now();
    drop(rig);

    // В очереди ещё шесть чтений по 400 мс: без отмены остановка шла бы больше секунды.
    let took = started.elapsed();
    assert!(took < Duration::from_millis(700), "остановка шла {took:?}");
}
