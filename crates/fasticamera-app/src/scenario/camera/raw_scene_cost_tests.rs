//! Тесты цены записи: разность счётчиков, насыщение, форма «не измерено».

use super::*;

fn snapshot(copies: u64, nanos_total: u64, nanos_max: u64) -> FullResultSnapshot {
    FullResultSnapshot {
        copies,
        copy_nanos_total: nanos_total,
        copy_nanos_max: nanos_max,
        ..FullResultSnapshot::default()
    }
}

#[test]
fn the_cost_is_the_difference_of_the_cumulative_counters_not_their_totals() {
    let before = FullResultSnapshot {
        copy_failures: 1,
        blobs_written: 10,
        blob_bytes_written: 1_000,
        blob_entries_skipped: 2,
        blob_failures: 0,
        ..snapshot(100, 50_000_000, 900_000)
    };
    let after = FullResultSnapshot {
        copy_failures: 3,
        blobs_written: 70,
        blob_bytes_written: 7_000,
        blob_entries_skipped: 5,
        blob_failures: 1,
        ..snapshot(160, 110_000_000, 1_500_000)
    };

    let cost = FullResultCost::between(&before, &after);

    assert_eq!(cost.window, COST_WINDOW);
    assert_eq!(cost.copies, 60);
    assert_eq!(cost.copy_failures, 2);
    assert_eq!(cost.callback_thread_ms_total, 60.0);
    assert_eq!(cost.callback_thread_ms_avg, Some(1.0));
    assert_eq!(cost.callback_thread_ms_max_since_process_start, 1.5);
    assert_eq!(cost.blobs_written, 60);
    assert_eq!(cost.blob_bytes_written, 6_000);
    assert_eq!(cost.blob_entries_skipped, 3);
    assert_eq!(cost.blob_failures, 1);
}

#[test]
fn no_copies_in_the_window_means_no_average_instead_of_a_division_by_zero() {
    let same = snapshot(40, 8_000_000, 400_000);

    let cost = FullResultCost::between(&same, &same);

    assert_eq!(cost.copies, 0);
    assert_eq!(cost.callback_thread_ms_total, 0.0);
    assert_eq!(cost.callback_thread_ms_avg, None);
}

#[test]
fn hub_lock_cost_is_the_difference_of_cumulative_counters_per_role() {
    use raw_frame_stream::{HubLockCounters, LockTimeCounters};
    let lock = |samples, total_nanos, max_nanos| LockTimeCounters {
        samples,
        total_nanos,
        max_nanos,
        ..Default::default()
    };
    let before = HubLockCounters {
        camera_wait: lock(10, 1_000_000, 500_000),
        ..Default::default()
    };
    let after = HubLockCounters {
        camera_wait: lock(14, 5_000_000, 2_500_000),
        consumers_hold: lock(3, 3_000_000, 2_000_000),
        ..Default::default()
    };

    let cost = HubLockCost::between(&before, &after);

    assert_eq!(cost.camera_wait.samples, 4);
    assert_eq!(cost.camera_wait.total_ms, 4.0);
    assert_eq!(cost.camera_wait.avg_ms, Some(1.0));
    assert_eq!(cost.camera_wait.max_ms_since_process_start, 2.5);
    assert_eq!(cost.consumers_hold.samples, 3);
    assert_eq!(cost.camera_hold.samples, 0, "роль без проходов даёт нуль");
    assert_eq!(cost.camera_hold.avg_ms, None);
    let backwards = HubLockCost::between(&after, &before);
    assert_eq!(backwards.camera_wait.samples, 0, "счётчик назад насыщается нулём");
}

#[test]
fn a_counter_that_went_backwards_saturates_at_zero() {
    let cost = FullResultCost::between(&snapshot(100, 9_000_000, 1), &snapshot(10, 1_000_000, 1));

    assert_eq!(cost.copies, 0);
    assert_eq!(cost.callback_thread_ms_total, 0.0);
}

#[test]
fn a_run_without_the_closing_report_and_the_read_scene_names_every_cost_it_does_not_have() {
    let items = uncaptured_costs(CostCapture {
        recorder_closing: false,
        scene_read: false,
    });

    let sections: Vec<SkippedSection> = items.iter().map(|item| item.section).collect();
    assert_eq!(
        sections,
        [
            SkippedSection::RecorderPhaseTimings,
            SkippedSection::RecorderCounters,
            SkippedSection::SensorSubscriptionRejects,
            SkippedSection::ReaderPoolExhaustions
        ]
    );
    assert!(
        items
            .iter()
            .all(|item| item.why == super::super::raw_scene_plan::SkipKind::NotCaptured)
    );
}

#[test]
fn what_the_run_captured_is_not_listed_as_missing() {
    let only_closing_missing = uncaptured_costs(CostCapture {
        recorder_closing: false,
        scene_read: true,
    });
    let only_scene_unread = uncaptured_costs(CostCapture {
        recorder_closing: true,
        scene_read: false,
    });

    assert_eq!(only_closing_missing.len(), 3);
    assert!(
        only_closing_missing
            .iter()
            .all(|item| item.section != SkippedSection::ReaderPoolExhaustions)
    );
    assert_eq!(
        only_scene_unread.iter().map(|item| item.section).collect::<Vec<_>>(),
        [SkippedSection::ReaderPoolExhaustions]
    );
    assert!(
        uncaptured_costs(CostCapture {
            recorder_closing: true,
            scene_read: true
        })
        .is_empty(),
        "измерено всё — пропущенного нет"
    );
}
