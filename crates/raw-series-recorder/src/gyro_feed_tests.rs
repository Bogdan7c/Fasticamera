use std::num::NonZeroUsize;

use shell_contract::motion::AngularVelocity;

use super::*;

#[derive(Default)]
struct CollectingSink {
    samples: Vec<GyroSample>,
    fail_next: bool,
}

impl GyroSink for CollectingSink {
    fn append(&mut self, samples: &[GyroSample]) -> Result<(), SeriesWriteError> {
        if self.fail_next {
            return Err(SeriesWriteError::Poisoned);
        }
        self.samples.extend_from_slice(samples);
        Ok(())
    }
}

fn sample_at_ms(millis: i64) -> GyroSample {
    GyroSample {
        time: BoottimeNanos::from_nanos(millis * 1_000_000),
        velocity: AngularVelocity {
            x_rad_per_s: millis as f32,
            y_rad_per_s: 0.0,
            z_rad_per_s: 0.0,
        },
    }
}

fn ring_with(capacity: usize) -> Arc<MotionRing> {
    Arc::new(MotionRing::new(
        NonZeroUsize::new(capacity).expect("ёмкость больше нуля"),
    ))
}

fn times_ms(sink: &CollectingSink) -> Vec<i64> {
    sink.samples
        .iter()
        .map(|sample| sample.time.as_nanos() / 1_000_000)
        .collect()
}

#[test]
fn starts_margin_before_first_frame_and_never_repeats_samples() {
    let ring = ring_with(100);
    for millis in 0..=20 {
        ring.push(sample_at_ms(millis));
    }
    let first_frame = SensorTimestamp::from_nanos(10_000_000);
    let mut feed = GyroFeed::starting_before(Arc::clone(&ring), first_frame, Duration::from_millis(4));
    let mut sink = CollectingSink::default();

    feed.pull_new_samples(&mut sink).expect("подача");
    assert_eq!(times_ms(&sink).first(), Some(&6), "запас 4 мс до метки 10 мс");
    assert_eq!(times_ms(&sink).last(), Some(&20));

    ring.push(sample_at_ms(21));
    ring.push(sample_at_ms(22));
    feed.pull_new_samples(&mut sink).expect("подача");
    feed.pull_new_samples(&mut sink)
        .expect("повторная подача без новых показаний");
    assert_eq!(
        times_ms(&sink),
        (6..=22).collect::<Vec<i64>>(),
        "каждое показание ровно один раз"
    );
}

#[test]
fn samples_survive_a_ring_smaller_than_the_series_when_pulled_in_time() {
    let ring = ring_with(5);
    let mut feed = GyroFeed::starting_before(Arc::clone(&ring), SensorTimestamp::from_nanos(0), Duration::ZERO);
    let mut sink = CollectingSink::default();
    for millis in 0..40 {
        ring.push(sample_at_ms(millis));
        if millis % 4 == 3 {
            feed.pull_new_samples(&mut sink).expect("подача");
        }
    }
    assert_eq!(
        times_ms(&sink),
        (0..40).collect::<Vec<i64>>(),
        "кольцо на 5 показаний, а серия на 40"
    );
}

#[test]
fn failed_append_does_not_advance_the_cursor() {
    let ring = ring_with(10);
    ring.push(sample_at_ms(1));
    let mut feed = GyroFeed::starting_before(Arc::clone(&ring), SensorTimestamp::from_nanos(0), Duration::ZERO);
    let mut failing = CollectingSink {
        fail_next: true,
        ..CollectingSink::default()
    };
    assert!(feed.pull_new_samples(&mut failing).is_err());
    let mut healthy = CollectingSink::default();
    feed.pull_new_samples(&mut healthy).expect("подача");
    assert_eq!(times_ms(&healthy), vec![1], "показание не потеряно после сбоя записи");
}

#[test]
fn tail_waits_for_gyro_clock_and_reports_silent_sensor() {
    let ring = ring_with(10);
    ring.push(sample_at_ms(5));
    let mut feed = GyroFeed::starting_before(Arc::clone(&ring), SensorTimestamp::from_nanos(0), Duration::ZERO);
    let mut sink = CollectingSink::default();
    let outcome = feed
        .pull_tail(
            &mut sink,
            SensorTimestamp::from_nanos(5_000_000),
            Duration::from_millis(10),
            Duration::from_millis(1),
            Duration::from_millis(30),
            || false,
        )
        .expect("хвост");
    assert_eq!(
        outcome,
        TailOutcome::SensorSilent,
        "датчик остановился на 5 мс, до 15 мс не дошёл"
    );

    ring.push(sample_at_ms(16));
    let outcome = feed
        .pull_tail(
            &mut sink,
            SensorTimestamp::from_nanos(5_000_000),
            Duration::from_millis(10),
            Duration::from_millis(1),
            Duration::from_millis(30),
            || false,
        )
        .expect("хвост");
    assert_eq!(outcome, TailOutcome::Covered);
    assert_eq!(times_ms(&sink), vec![5, 16]);
}

#[test]
fn cancelling_while_waiting_for_the_tail_is_not_reported_as_a_silent_sensor() {
    let ring = ring_with(10);
    ring.push(sample_at_ms(5));
    let mut feed = GyroFeed::starting_before(Arc::clone(&ring), SensorTimestamp::from_nanos(0), Duration::ZERO);
    let mut sink = CollectingSink::default();
    let outcome = feed
        .pull_tail(
            &mut sink,
            SensorTimestamp::from_nanos(5_000_000),
            Duration::from_millis(10),
            Duration::from_millis(1),
            Duration::from_secs(60),
            || true,
        )
        .expect("хвост");
    assert_eq!(outcome, TailOutcome::CancelledWhileWaiting);
    assert_eq!(times_ms(&sink), vec![5], "то, что уже было в кольце, отдано серии");
}
