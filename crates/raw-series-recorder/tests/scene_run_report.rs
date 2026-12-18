//! Итог работы рекордера после остановки: цена стадий по времени и счёт датчиков (замер цены сцены на телефоне).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use common::sensors::{descriptor, gyro_at, raw_description};
use common::*;
use raw_series::scene::SensorKind;
use raw_series_recorder::{SensorFeed, SensorReading, StopReason, SubscriptionRejects};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::MotionRing;
use shell_contract::raw_sensor::{RawSensorKind, RawSensorSample, RawSensorSubscription};
use shell_contract::sensor_ring::SampleRing;

/// Медленный накопитель виден в цене как «время на накопитель», а не как «прочая работа писателя».
#[test]
fn a_slow_storage_is_charged_to_the_storage_phase_and_the_phases_do_not_overlap() {
    let write_delay = Duration::from_millis(30);
    let (storage, _probe) = ScriptedStorage::new(SinkBehavior {
        write_delay,
        ..SinkBehavior::default()
    });
    let rig = SceneRig::with_options(
        "report-slow-storage",
        RigOptions {
            storage,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-slow-storage");
    rig.start_recording(&run, 2);
    rig.main.offer_settled(2 + 5);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let costs = finished.run_report.costs;
    let call = costs.writer.frame_call.expect("кадры записаны");
    let storage = costs.writer.frame_bytes_to_storage.expect("накопитель измерен");
    let rest = costs.writer.frame_other_work.expect("остаток измерен");
    assert_eq!(call.count, 5, "по замеру на каждый записанный кадр");
    assert!(
        storage.p50 >= write_delay,
        "накопитель держал запись {write_delay:?} на кадр, а в цене {:?}",
        storage.p50
    );
    assert_eq!(
        storage.total + rest.total,
        call.total,
        "фазы не пересекаются: вместе они весь вызов"
    );
    assert!(
        rest.p50 < write_delay,
        "прочая работа писателя не съела время накопителя: {:?}",
        rest.p50
    );
    let stage = costs.main;
    assert!(stage.write_blob.is_some(), "капля ответа камеры меряется отдельно");
    assert!(stage.stage_frame.is_some());
    assert_eq!(costs.secondary, None, "второго потока в сцене не было");
}

/// Счёт датчиков совпадает с тем, что лежит в файлах сцены; не-число подписки видно; у датчика без подписки
/// счёта подписки нет (а не ноль); потеря названа числом.
#[test]
fn sensor_counts_match_the_scene_files_and_name_the_subscription_rejects() {
    let rig = SceneRig::new("report-sensors");
    let gyro_ring = Arc::new(MotionRing::new(NonZeroUsize::new(8).unwrap()));
    let light_ring = Arc::new(SampleRing::<RawSensorSample>::new(NonZeroUsize::new(64).unwrap()));
    let light = RawSensorSubscription::new(
        Arc::clone(&light_ring),
        raw_description(
            RawSensorKind::Vendor {
                string_type: "qti.light".to_owned(),
            },
            "light",
        ),
        Box::new(()),
    );
    let setup = SceneSetup {
        sensors: vec![
            SensorFeed::gyroscope(Arc::clone(&gyro_ring), descriptor(SensorKind::Gyroscope, "gyro", 3)).unwrap(),
            SensorFeed::raw(light),
        ],
        ..SceneSetup::default()
    };
    let run = rig.prepare("scene-report-sensors", setup).expect("сцена готовится");
    let boundary = rig.start_recording(&run, 1);
    let base = rig.main.timestamp_of(boundary.0).as_nanos();
    rig.main.offer_settled(1 + 2);

    for step in 0..4 {
        gyro_ring.push(gyro_at(base + step * 2_500_000));
    }
    std::thread::sleep(Duration::from_millis(300));
    for step in 4..44 {
        gyro_ring.push(gyro_at(base + step * 2_500_000)); // 40 в кольцо на 8: 32 вытеснено
    }
    // Одно показание света с не-числом и одно нормальное: подписка отбрасывает первое.
    let mut broken = [120.0_f32; 16];
    broken[3] = f32::NAN;
    light_ring.push(RawSensorSample::from_values(
        BoottimeNanos::from_nanos(base + 1_000_000),
        &broken,
    ));
    light_ring.push(RawSensorSample::from_values(
        BoottimeNanos::from_nanos(base + 2_000_000),
        &[120.0; 16],
    ));
    std::thread::sleep(Duration::from_millis(300));
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let report = &finished.run_report;
    assert_eq!(report.sensors.len(), 2);
    let gyro = &report.sensors[0];
    assert_eq!(gyro.kind, SensorKind::Gyroscope);
    let SensorReading::Read(gyro_count) = gyro.reading else {
        panic!("гироскоп читался: {gyro:?}");
    };
    assert_eq!(gyro_count.samples_lost, 32);
    assert_eq!(gyro_count.loss_events, 1);
    assert_eq!(gyro_count.samples_recorded, 4 + 8, "до потери и уцелевшие после");
    assert_eq!(gyro_count.subscription_rejects, SubscriptionRejects::NoSubscription);

    let light = &report.sensors[1];
    let SensorReading::Read(light_count) = light.reading else {
        panic!("свет читался: {light:?}");
    };
    assert_eq!(light_count.samples_recorded, 1);
    assert_eq!(light_count.subscription_rejects, SubscriptionRejects::NonFinite(1));

    // Тот же счёт — в итоговом манифесте сцены: рекордер ничего не придумал.
    finished.assert_verifies();
    let reader = finished.reader();
    let in_manifest: Vec<u64> = reader
        .sensors()
        .into_iter()
        .map(|(_, sensor)| sensor.summary.expect("итог датчика").samples)
        .collect();
    assert_eq!(in_manifest, [gyro_count.samples_recorded, light_count.samples_recorded]);
}

/// Сцена, остановленная до первого кадра, датчики не читала: в отчёте «не читали», а не нули.
#[test]
fn a_scene_stopped_before_any_frame_reports_its_sensors_as_not_read_instead_of_zeros() {
    let rig = SceneRig::new("report-not-read");
    let gyro_ring = Arc::new(MotionRing::new(NonZeroUsize::new(8).unwrap()));
    let setup = SceneSetup {
        sensors: vec![SensorFeed::gyroscope(gyro_ring, descriptor(SensorKind::Gyroscope, "gyro", 3)).unwrap()],
        ..SceneSetup::default()
    };
    let run = rig.prepare("scene-report-not-read", setup).expect("сцена готовится");
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.run_report.sensors.len(), 1);
    assert_eq!(finished.run_report.sensors[0].reading, SensorReading::NotRead);
    assert_eq!(
        finished.run_report.costs.writer.frame_call, None,
        "кадров не писали: цены нет, а не нуль"
    );
}

/// Вторая камера — свои фазы стадии A.
#[test]
fn a_second_camera_gets_its_own_stage_costs() {
    let rig = SceneRig::with_options(
        "report-secondary",
        RigOptions {
            with_secondary_camera: true,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-report-secondary");
    rig.start_recording(&run, 2);
    rig.main.offer_settled(2 + 3);
    rig.secondary.as_ref().expect("вторая камера").offer_settled(2 + 3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let costs = finished.run_report.costs;
    let secondary = costs
        .secondary
        .expect("у сцены с двумя камерами цена второго потока есть");
    assert!(secondary.stage_frame.is_some());
    assert!(costs.main.stage_frame.is_some());
}
