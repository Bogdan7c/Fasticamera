//! Гироскоп, гравитация и ориентация: метки у потребителя — это `leg.to_pc` записанных, значения те же.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::panic, reason = "тесты: отказ роняет тест с причиной")]

mod services_support;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use camera_source::{SourceEvent, SourceEventListener};
use raw_series::scene::SensorKind;
use replay_camera::services::boottime_now_ns;
use services_support::{Events, Stand, sleep_until, stand};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravityReading;
use shell_contract::motion::{GyroRequest, GyroSample, GyroSubscription, SensorRate};
use shell_contract::orientation::DeviceOrientation;

const MS: i64 = 1_000_000;
/// Длина синтетической сцены: 30 кадров на 60 к/с.
const LAP_NS: i64 = 500 * MS;

fn request() -> GyroRequest {
    GyroRequest {
        rate: SensorRate::new(NonZeroU32::new(400).expect("частота")),
        retained: Duration::from_secs(5),
    }
}

/// Записанные показания вида `kind`: (метка сцены, числа).
fn recorded(stand: &Stand, kind: SensorKind) -> Vec<(i64, [u32; 3])> {
    let sensor = stand
        .truth
        .sensors
        .iter()
        .find(|sensor| sensor.descriptor.kind == kind)
        .expect("датчик в сцене");
    sensor
        .samples
        .iter()
        .map(|sample| {
            let values = sample.values.as_slice();
            (sample.time.as_nanos(), [0, 1, 2].map(|axis| values[axis].to_bits()))
        })
        .collect()
}

fn received(subscription: &GyroSubscription) -> Vec<GyroSample> {
    subscription
        .ring()
        .samples_between(BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(i64::MAX))
}

fn bits(sample: &GyroSample) -> [u32; 3] {
    [
        sample.velocity.x_rad_per_s.to_bits(),
        sample.velocity.y_rad_per_s.to_bits(),
        sample.velocity.z_rad_per_s.to_bits(),
    ]
}

#[test]
fn three_laps_give_recorded_values_at_translated_times_in_ascending_order() {
    let stand = stand("gyro_laps", |_| {});
    let gyro = stand
        .services()
        .motion
        .expect("движение")
        .start_gyro(request())
        .expect("гироскоп");
    let recorded = recorded(&stand, SensorKind::Gyroscope);
    let mut laps = Vec::new();
    for _ in 0..3 {
        let leg = stand.begin_leg();
        sleep_until(leg.pc_start_ns + LAP_NS);
        stand.timeline.end_leg(leg.id, leg.pc_start_ns + LAP_NS);
        laps.push(leg);
    }
    thread::sleep(Duration::from_millis(30));
    let samples = received(&gyro);
    let times: Vec<i64> = samples.iter().map(|sample| sample.time.as_nanos()).collect();
    assert!(
        times.windows(2).all(|pair| pair[0] < pair[1]),
        "метки возрастают строго"
    );
    assert_eq!(
        gyro.ring().stats().rejected_out_of_order,
        0,
        "кольцо ничего не отвергло"
    );

    let mut explained = 0;
    for (number, leg) in laps.iter().enumerate() {
        // Всё, что записано от начала отрезка до его конца, дошло; на первом витке — ещё и предыстория.
        let from = if number == 0 { i64::MIN } else { leg.scene_start_ns };
        // Хвост в пределах шага потока перед сменой отрезка может не успеть уйти: новый отрезок его вытесняет.
        let until = leg.to_scene(leg.pc_start_ns + LAP_NS - 10 * MS);
        for (scene_ns, values) in recorded.iter().filter(|(ns, _)| *ns >= from && *ns <= until) {
            let found = samples
                .iter()
                .find(|sample| sample.time.as_nanos() == leg.to_pc(*scene_ns))
                .unwrap_or_else(|| panic!("виток {number}: нет отсчёта сцены {scene_ns}"));
            assert_eq!(bits(found), *values, "значения те же");
            explained += 1;
        }
    }
    // Чужих нет: остаток — только предыстория следующих витков, не пересёкшаяся с уже отданным.
    for sample in &samples {
        assert!(
            laps.iter().any(|leg| {
                recorded
                    .iter()
                    .any(|(ns, values)| leg.to_pc(*ns) == sample.time.as_nanos() && *values == bits(sample))
            }),
            "отсчёт не из сцены: {sample:?}"
        );
    }
    assert!(explained > 500, "за три витка по полсекунды на 400 Гц: {explained}");
}

#[test]
fn gyro_covers_each_frame_window_by_the_time_the_frame_is_delivered() {
    let stand = stand("gyro_window", |_| {});
    let gyro = stand
        .services()
        .motion
        .expect("движение")
        .start_gyro(request())
        .expect("гироскоп");
    let recorded = recorded(&stand, SensorKind::Gyroscope);
    let leg = stand.begin_leg();
    let frame_ns = 16_666_667;
    for frame in 0..29 {
        let scene_ns = stand.first_frame_ns + frame * frame_ns;
        // Момент подачи кадра: его метка плюс задержка доставки 40 мс.
        sleep_until(leg.to_pc(scene_ns) + 40 * MS);
        let samples = received(&gyro);
        for (wanted, _) in recorded
            .iter()
            .filter(|(ns, _)| (scene_ns - frame_ns..=scene_ns + frame_ns).contains(ns))
        {
            assert!(
                samples
                    .iter()
                    .any(|sample| sample.time.as_nanos() == leg.to_pc(*wanted)),
                "кадр {frame}: к подаче нет отсчёта {wanted}"
            );
        }
    }
}

#[test]
fn a_subscription_opened_midway_starts_from_the_current_place() {
    let stand = stand("gyro_midway", |_| {});
    let motion = stand.services().motion.expect("движение");
    let early = motion.start_gyro(request()).expect("первая подписка");
    let leg = stand.begin_leg();
    sleep_until(leg.pc_start_ns + 200 * MS);
    let joined_at = boottime_now_ns();
    let late = motion.start_gyro(request()).expect("вторая подписка");
    sleep_until(leg.pc_start_ns + 350 * MS);
    let late_samples = received(&late);
    let first = late_samples
        .first()
        .expect("поздняя подписка получает отсчёты")
        .time
        .as_nanos();
    assert!(
        first >= joined_at && first < joined_at + 10 * MS,
        "с места подключения: {}",
        first - joined_at
    );
    // Ранняя подписка видит предысторию и то же самое после подключения второй.
    let early_samples = received(&early);
    assert!(early_samples[0].time.as_nanos() < leg.pc_start_ns);
    assert!(late_samples.iter().all(|sample| early_samples.contains(sample)
        || sample.time.as_nanos() > early_samples.last().expect("есть").time.as_nanos()));
}

#[test]
fn dropping_a_subscription_stops_its_stream() {
    let stand = stand("gyro_stop", |_| {});
    let gyro = stand
        .services()
        .motion
        .expect("движение")
        .start_gyro(request())
        .expect("гироскоп");
    let ring = Arc::clone(gyro.ring());
    let leg = stand.begin_leg();
    sleep_until(leg.pc_start_ns + 100 * MS);
    drop(gyro);
    let stored = ring.stats().stored;
    assert!(stored > 0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(ring.stats().stored, stored, "после сброса подписки поток молчит");
}

#[test]
fn gravity_is_shared_and_carries_recorded_vectors() {
    let stand = stand("gravity", |_| {});
    let motion = stand.services().motion.expect("движение");
    let first = motion.start_gravity().expect("гравитация");
    let second = motion.start_gravity().expect("гравитация ещё раз");
    assert!(
        Arc::ptr_eq(first.slot(), second.slot()),
        "один ящик на всех, как на телефоне"
    );
    let leg = stand.begin_leg();
    sleep_until(leg.pc_start_ns + 150 * MS);
    let GravityReading::Latest { sample, .. } = first.slot().read() else {
        panic!("гравитация не пришла");
    };
    let recorded = recorded(&stand, SensorKind::Gravity);
    let (scene_ns, values) = recorded
        .iter()
        .find(|(ns, _)| leg.to_pc(*ns) == sample.time.as_nanos())
        .expect("показание из сцены");
    assert!(leg.to_pc(*scene_ns) <= boottime_now_ns());
    assert_eq!(
        [sample.vector.x, sample.vector.y, sample.vector.z].map(f32::to_bits),
        *values
    );
}

#[test]
fn upright_accelerometer_of_the_scene_reports_portrait_once() {
    let stand = stand("orientation", |_| {});
    let subscription = stand
        .services()
        .motion
        .expect("движение")
        .start_orientation()
        .expect("ориентация");
    let events = Arc::new(Events::default());
    stand
        .replay
        .start_events(Arc::clone(&events) as Arc<dyn SourceEventListener>);
    let leg = stand.begin_leg();
    sleep_until(leg.pc_start_ns + 450 * MS);
    let orientations: Vec<_> = events
        .0
        .lock()
        .expect("события")
        .iter()
        .filter(|event| matches!(event, SourceEvent::Orientation(_)))
        .copied()
        .collect();
    assert_eq!(orientations, [SourceEvent::Orientation(DeviceOrientation::Portrait)]);
    // Вход прорежен до 50 Гц классификатором, а счётчик считает всё пришедшее (100 Гц сцены).
    assert!(subscription.accelerometer_samples() > 40);
    drop(subscription);
}
