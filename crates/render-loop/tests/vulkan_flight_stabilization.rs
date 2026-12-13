//! Журнал стабилизации на настоящем `VulkanDisplayBackend` (RADV): взвод видео со стабилизатором, подключение кодера,
//! запись, стоп и снятие взвода. Проверяется ПРОВОДКА: номер экземпляра, записи слоя из потока рендера, связь
//! записей выхода с шагами видео и сырые отсчёты гироскопа кольца без дублей. Тонкая логика записей — в тестах ленты
//! журнала (`video_stabilization/journal_tape_tests`).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::BTreeSet;
use std::sync::Arc;

use camera_contract::geometry::SensorOrientation;
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalDesired, JournalLayer, LayerSet};
use lens_flip_rig::{BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, passport_for, render_config};
use live_orientation_rig::{Bench, stabilized_spec};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use support::{Journal, fake_surface};
use video_path_rig::arm;
use video_stabilization::VideoOrientationHint;
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{headless_camera_backend_with_white_or_skip, held_white};

/// Стенд видеопути с журналом: как `Bench::start`, но приёмник журнала подключён ДО присоединения surface.
fn journaled_bench(sink: frame_journal::JournalSink) -> Option<Bench> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_look_ahead_frames: live_orientation_rig::LOOK_AHEAD as u32,
        ..RawFrameStreamConfig::default()
    });
    let motion = denoise_rig::FakeMotionSource::new(true);
    let backend = headless_camera_backend_with_white_or_skip(
        &render_config(),
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
        held_white(MANUAL_KELVIN),
    )?;
    let mut backend = backend
        .with_journal(sink)
        .with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let epoch = stream.producer().begin_stream(passport).epoch;
    Some(Bench {
        backend,
        stream,
        epoch,
        returned: Arc::new(Returned::default()),
        journal,
        motion,
        frame_index: 0,
        sequence: 1,
        now_ns: GRAY_TS,
    })
}

fn keys(file: &JournalFile, kind: &str) -> BTreeSet<(u64, i64)> {
    file.of_kind(kind)
        .iter()
        .map(|record| {
            (
                record["seq"].as_u64().expect("seq"),
                record["sensor_ns"].as_i64().expect("sensor_ns"),
            )
        })
        .collect()
}

#[test]
fn a_stabilized_recording_journals_the_layer_from_the_render_thread_and_joins_it_with_the_steps() {
    let desired = JournalDesired::enabled(LayerSet::empty().with(JournalLayer::Stabilization));
    let probe = JournalProbe::recording_with("stab-wiring", desired, JournalProbe::quick_config());
    let Some(mut bench) = journaled_bench(probe.sink()) else {
        return;
    };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(8);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Portrait90),
        render_loop::viewfinder::VideoProbeCommandOutcome::Applied
    );
    bench.drive(40);
    bench.stop_normally();
    let degraded_by_diagnostics = bench.probe().stabilizer_degraded_frames;
    bench.finish();
    let file = probe.finish();

    // Настройки: создание и старт записи; старт записи принадлежит тому экземпляру, что пишет кадры.
    let configs = file.of_kind("stab_config");
    let recording_start: Vec<_> = configs
        .iter()
        .filter(|record| record["reason"] == "recording_start")
        .collect();
    assert_eq!(recording_start.len(), 1, "старт записи — одна запись настроек");
    assert!(configs.iter().any(|record| record["reason"] == "created"));
    let live_instance = recording_start[0]["instance"].as_u64().expect("instance");
    let instances: Vec<u64> = configs
        .iter()
        .filter(|record| record["reason"] == "created")
        .map(|record| record["instance"].as_u64().expect("instance"))
        .collect();
    assert!(
        instances.windows(2).all(|pair| pair[0] < pair[1]),
        "номера растут: {instances:?}"
    );
    assert!(instances.contains(&live_instance));
    assert_eq!(recording_start[0]["mode"], "standard");

    // Управление: заморозка с ориентацией файла, освобождение после стопа, снятие экземпляра при разоружении.
    let controls: Vec<(u64, &str)> = file
        .of_kind("stab_control")
        .iter()
        .filter(|record| record["instance"].as_u64() == Some(live_instance))
        .map(|record| {
            (
                record["before_frame_id"].as_u64().expect("frame"),
                record["op"].as_str().expect("op"),
            )
        })
        .collect();
    let ops: Vec<&str> = controls.iter().map(|(_, op)| *op).collect();
    assert!(ops.contains(&"orientation_freeze"), "{ops:?}");
    assert!(ops.contains(&"orientation_release"), "{ops:?}");
    assert_eq!(
        ops.last(),
        Some(&"dropped"),
        "последним экземпляр снят при разоружении: {ops:?}"
    );
    let freeze = file
        .of_kind("stab_control")
        .into_iter()
        .find(|record| record["op"] == "orientation_freeze")
        .expect("заморозка записана");
    assert_eq!(freeze["orientation"], "portrait90");

    // Кадры: вход на каждый подданный кадр, выход отстаёт, ключ выхода совпадает с ключом шага видео.
    let inputs = keys(&file, "stab_input");
    let outputs = keys(&file, "stab_frame");
    assert!(inputs.len() >= 40, "входы записаны: {}", inputs.len());
    assert!(
        !outputs.is_empty() && outputs.len() < inputs.len(),
        "выходов меньше входов на глубину окна"
    );
    assert!(outputs.is_subset(&inputs), "каждый выход — это ранее поданный вход");
    let steps = keys(&file, "video_step");
    assert!(!steps.is_empty());
    assert!(
        steps.is_subset(&outputs),
        "каждый шаг видео рисует кадр, выход которого записан под тем же ключом (seq, sensor_ns)"
    );
    assert!(
        file.of_kind("stab_input")
            .iter()
            .all(|record| record["instance"].as_u64().is_some())
    );

    // Гироскоп: отсчёты кольца идут подряд без повторов и дыр.
    let mut times: Vec<i64> = Vec::new();
    for record in file.of_kind("gyro_samples") {
        times.extend(
            record["ts"]
                .as_array()
                .expect("ts")
                .iter()
                .map(|time| time.as_i64().expect("время")),
        );
    }
    assert!(times.len() > 100, "сырые отсчёты записаны: {}", times.len());
    assert!(
        times.windows(2).all(|pair| pair[1] - pair[0] == 2_500_000),
        "каждый отсчёт ровно один раз и подряд"
    );

    // Деградации: событий основы столько же, на сколько вырос счётчик диагностики.
    let degraded_events = file.events("stabilization_degraded").len() as u64;
    assert_eq!(degraded_events, degraded_by_diagnostics);
    assert_eq!(file.records_lost, 0, "очередь журнала не переполнилась");
}
