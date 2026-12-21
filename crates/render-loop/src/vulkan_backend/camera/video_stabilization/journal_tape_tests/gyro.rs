//! Сырые отсчёты гироскопа в журнале: каждый ровно один раз, «высокая вода», курсор при смене кольца.

use frame_journal::JournalLayer;
use shell_contract::motion::GyroSample;

use super::super::*;
use super::rig::{GYRO_PERIOD_NS, RingFill, Scenario, gyro_sample, journaled_gyro};
use crate::vulkan_backend::camera::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;

/// Каждый отсчёт кольца из охваченного интервала — в журнале ровно один раз, без дублей и дыр.
fn assert_every_sample_once(outcome: &super::rig::Outcome) {
    let journaled = journaled_gyro(&outcome.file);
    assert!(journaled.len() > 40, "отсчёты записаны: {}", journaled.len());
    for pair in journaled.windows(2) {
        assert_eq!(
            pair[1].0 - pair[0].0,
            GYRO_PERIOD_NS,
            "соседние отсчёты идут через период датчика: без дубля (0) и без дыры (больше)"
        );
    }
    for &(time_ns, x, y, z) in &journaled {
        let expected = gyro_sample(time_ns / GYRO_PERIOD_NS).velocity;
        assert_eq!(
            (x, y, z),
            (expected.x_rad_per_s, expected.y_rad_per_s, expected.z_rad_per_s),
            "значения отсчёта в {time_ns} нс — те же, что в кольце"
        );
    }
}

#[test]
fn overlapping_frame_windows_put_each_ring_sample_into_the_journal_exactly_once() {
    let mut scenario = Scenario::new(14);
    scenario.fill = RingFill::Progressive;
    let outcome = scenario.run();
    assert_every_sample_once(&outcome);

    // Окна кадров перекрываются: стабилизатор видел отсчёты многократно, а журнал записал каждый один раз.
    let inputs = outcome.file.of_kind("stab_input");
    let seen_by_the_stabilizer: u64 = inputs
        .iter()
        .map(|record| record["push"]["samples"].as_u64().unwrap())
        .sum();
    let journaled = journaled_gyro(&outcome.file).len() as u64;
    assert!(
        seen_by_the_stabilizer > journaled,
        "контроль перекрытия: окна суммарно {seen_by_the_stabilizer} отсчётов, в журнале {journaled}"
    );
}

#[test]
fn gyro_high_water_is_the_last_sample_given_to_the_stabilizer_and_never_goes_back() {
    let mut scenario = Scenario::new(10);
    scenario.fill = RingFill::Upfront;
    let outcome = scenario.run();
    assert_every_sample_once(&outcome);

    // Идём по файлу: перед каждым `stab_input` «высокая вода» равна времени последнего записанного отсчёта.
    let mut last_journaled_ns: Option<i64> = None;
    let mut previous_water: Option<i64> = None;
    let mut inputs_seen = 0;
    for line in &outcome.file.lines {
        match line["k"].as_str() {
            Some("gyro_samples") => last_journaled_ns = line["ts"].as_array().unwrap().last().and_then(|t| t.as_i64()),
            Some("stab_input") => {
                inputs_seen += 1;
                let water = line["gyro_hwm_ns"].as_i64();
                assert_eq!(water, last_journaled_ns, "высокая вода = последний поданный отсчёт");
                assert!(
                    water >= previous_water,
                    "высокая вода не убывает: {previous_water:?} -> {water:?}"
                );
                assert!(
                    water.unwrap() >= line["push"]["last_ns"].as_i64().unwrap(),
                    "стабилизатор не мог использовать отсчёт позже высокой воды"
                );
                previous_water = water;
            }
            _ => {}
        }
    }
    assert_eq!(inputs_seen, 10);
    // Кольцо заполнено заранее до конца сценария, но подано стабилизатору только то, что попало в окна кадров.
    let ring_last_ns = (super::rig::frame_ts(10) + 120_000_000) / GYRO_PERIOD_NS * GYRO_PERIOD_NS;
    let first_water = outcome.file.of_kind("stab_input")[0]["gyro_hwm_ns"].as_i64().unwrap();
    assert!(
        first_water < ring_last_ns - 100_000_000,
        "на первом кадре подана только часть кольца: {first_water} из {ring_last_ns}"
    );
}

#[test]
fn the_journal_cursor_survives_a_ring_swap_without_duplicates_or_holes() {
    let mut rig = Scenario::new(14).start();
    for _ in 0..7 {
        rig.feed_next_frame();
    }
    rig.switch_to_fresh_ring_with_same_history();
    while rig.next_frame < 14 {
        rig.feed_next_frame();
    }
    let outcome = rig.finish();
    assert_every_sample_once(&outcome);
    let swaps: Vec<_> = outcome
        .file
        .of_kind("stab_control")
        .into_iter()
        .filter(|record| record["op"] == "ring_swapped")
        .collect();
    assert_eq!(
        swaps.len(),
        1,
        "смена кольца записана один раз, повторы того же кольца — нет"
    );
    assert_eq!(swaps[0]["before_frame_id"], 8, "перед подачей восьмого кадра");
}

#[test]
fn samples_are_written_in_batches_of_at_most_32_and_a_repeat_adds_nothing() {
    let probe = JournalProbe::recording_with(
        "gyro-batches",
        super::rig::Scenario::new(0).desired(),
        JournalProbe::quick_config(),
    );
    let mut tape = StabilizerJournalTape::attached(
        probe.sink(),
        StabilizerInstance::numbered(3),
        SharedGyroCursor::default(),
        frame_journal::record::StabMode::Action,
        8,
    );
    tape.begin_frame();
    assert!(tape.is_layer_active());
    let first: Vec<GyroSample> = (0..70).map(gyro_sample).collect();
    tape.note_gyro_delivered(&first);
    assert_eq!(tape.gyro_high_water_ns(), Some(69 * GYRO_PERIOD_NS));
    tape.note_gyro_delivered(&first);
    let overlapping: Vec<GyroSample> = (60..100).map(gyro_sample).collect();
    tape.note_gyro_delivered(&overlapping);
    assert_eq!(tape.gyro_high_water_ns(), Some(99 * GYRO_PERIOD_NS));
    let file = probe.finish();
    let sizes: Vec<u64> = file
        .of_kind("gyro_samples")
        .iter()
        .map(|record| record["count"].as_u64().unwrap())
        .collect();
    assert_eq!(
        sizes,
        vec![32, 32, 6, 30],
        "70 новых отсчётов, повтор — ничего, затем 30 новых из пересекающейся пачки"
    );
    let times = journaled_gyro(&file);
    assert_eq!(times.len(), 100);
    assert!(
        times
            .iter()
            .enumerate()
            .all(|(index, sample)| sample.0 == index as i64 * GYRO_PERIOD_NS)
    );
}

#[test]
fn a_disabled_layer_copies_no_samples_and_does_not_move_the_cursor() {
    let mut off_layer = Scenario::new(0);
    off_layer.layers = frame_journal::LayerSet::empty();
    let probe = JournalProbe::recording_with("gyro-layer-off", off_layer.desired(), JournalProbe::quick_config());
    let mut tape = StabilizerJournalTape::attached(
        probe.sink(),
        StabilizerInstance::numbered(3),
        SharedGyroCursor::default(),
        frame_journal::record::StabMode::Action,
        8,
    );
    tape.begin_frame();
    assert!(!tape.is_layer_active());
    assert!(
        probe.sink().is_base_active(),
        "основа идёт: слой выключен отдельно от журнала"
    );
    assert!(!probe.sink().is_layer_active(JournalLayer::Stabilization));
    let samples: Vec<GyroSample> = (0..40).map(gyro_sample).collect();
    tape.note_gyro_delivered(&samples);
    assert_eq!(tape.gyro_high_water_ns(), None, "слой выключен — курсор стоит");
    assert!(journaled_gyro(&probe.finish()).is_empty());
}

#[test]
fn a_recreated_stabilizer_shares_the_journal_cursor_and_does_not_write_the_same_samples_again() {
    let probe = JournalProbe::recording_with(
        "gyro-shared-cursor",
        super::rig::Scenario::new(0).desired(),
        JournalProbe::quick_config(),
    );
    let journal = crate::vulkan_backend::camera::journal::RenderJournal::new(probe.sink());
    let attach = |instance: u32| {
        StabilizerJournalTape::attached(
            probe.sink(),
            StabilizerInstance::numbered(instance),
            journal.gyro_cursor(),
            frame_journal::record::StabMode::Action,
            8,
        )
    };
    let (mut first, mut second) = (attach(1), attach(2));
    first.begin_frame();
    second.begin_frame();
    first.note_gyro_delivered(&(0..50).map(gyro_sample).collect::<Vec<_>>());
    // Новый экземпляр читает то же кольцо и получает отсчёты, часть которых первый уже записал.
    second.note_gyro_delivered(&(30..80).map(gyro_sample).collect::<Vec<_>>());
    assert_eq!(second.gyro_high_water_ns(), Some(79 * GYRO_PERIOD_NS));
    let times: Vec<i64> = journaled_gyro(&probe.finish()).iter().map(|sample| sample.0).collect();
    assert_eq!(
        times,
        (0..80).map(|index| index * GYRO_PERIOD_NS).collect::<Vec<_>>(),
        "каждый отсчёт один раз за журнал"
    );
}
