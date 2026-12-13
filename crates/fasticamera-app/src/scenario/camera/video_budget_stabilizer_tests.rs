//! Тесты счётчиков стабилизатора за окно записи: разность считается из снимков верно, перезапуск стабилизатора и его
//! отсутствие не роняют отчёт, форма раздела в JSON устойчива.

use render_loop::viewfinder::VideoProbeSinkDiagnostics;
use serde_json::json;

use super::*;

/// Показание с заданными счётчиками: порядок — деградированные, граница, горизонт, без вертикали, достроенные.
fn reading(active: bool, counters: [u64; 5]) -> StabilizerReading {
    StabilizerReading {
        active,
        counters: StabilizerCounters {
            degraded_frames: counters[0],
            frames_at_bounds_limit: counters[1],
            frames_at_horizon_limit: counters[2],
            frames_without_vertical_reference: counters[3],
            frames_with_fallback_metadata: counters[4],
        },
    }
}

fn snapshot(boottime_ns: i64, active: bool, counters: [u64; 5]) -> StabilizerSnapshot {
    StabilizerSnapshot::at(reading(active, counters), Some(boottime_ns))
}

#[test]
fn the_reading_takes_every_counter_of_the_render_status_into_its_own_field() {
    let probe = VideoProbeSinkDiagnostics {
        stabilization_active: true,
        stabilizer_degraded_frames: 7,
        ..VideoProbeSinkDiagnostics::default()
    };

    let reading = StabilizerReading::of(&probe);

    assert!(reading.active, "стабилизация активна по статусу рендера");
    assert_eq!(reading.counters.degraded_frames, 7);
    assert_eq!(
        reading.counters,
        StabilizerCounters {
            degraded_frames: 7,
            ..StabilizerCounters::default()
        },
        "остальные счётчики здоровья в чистом статусе нулевые"
    );
    assert_eq!(
        StabilizerReading::of(&VideoProbeSinkDiagnostics::default()),
        StabilizerReading::default(),
        "пробы нет — стабилизатора нет"
    );
}

#[test]
fn the_report_holds_the_difference_of_the_snapshots_per_counter_and_ignores_what_came_before_the_window() {
    let window = StabilizerWindow {
        before: snapshot(5_000_000_000, true, [10, 100, 7, 0, 30]),
        at_stop: snapshot(65_000_000_000, true, [14, 120, 9, 1, 35]),
        after: snapshot(65_400_000_000, true, [16, 124, 10, 1, 38]),
    };

    let report = StabilizerReport::of(&window);

    assert_eq!(report.presence, StabilizerPresence::Active);
    assert_eq!(
        report.delta,
        StabilizerCounters {
            degraded_frames: 6,
            frames_at_bounds_limit: 24,
            frames_at_horizon_limit: 3,
            frames_without_vertical_reference: 1,
            frames_with_fallback_metadata: 8,
        },
        "разность к сохранению файла: after - before, каждый счётчик свой"
    );
    assert_eq!(
        report.delta_until_stop,
        StabilizerCounters {
            degraded_frames: 4,
            frames_at_bounds_limit: 20,
            frames_at_horizon_limit: 2,
            frames_without_vertical_reference: 1,
            frames_with_fallback_metadata: 5,
        },
        "разность до остановки: at_stop - before, без хвоста стопа"
    );
    assert!(!report.counters_restarted);
    assert_eq!(
        report.before.boottime_ns,
        Some(5_000_000_000),
        "время снимка сохранено как есть"
    );
    assert_eq!(
        report.after.counters.frames_at_bounds_limit, 124,
        "сами снимки лежат в отчёте целиком"
    );
}

#[test]
fn without_a_stabilizer_the_section_says_so_and_has_zero_differences_instead_of_failing() {
    // Режим Off: стабилизатора нет ни на одном снимке, счётчики нулевые.
    let off = snapshot(1, false, [0; 5]);
    let window = StabilizerWindow {
        before: off,
        at_stop: snapshot(2, false, [0; 5]),
        after: snapshot(3, false, [0; 5]),
    };

    let report = StabilizerReport::of(&window);

    assert_eq!(report.presence, StabilizerPresence::NoStabilizer);
    assert_eq!(report.delta, StabilizerCounters::default());
    assert_eq!(report.delta_until_stop, StabilizerCounters::default());
    assert!(!report.counters_restarted);
    let json = serde_json::to_value(report).expect("раздел сериализуется");
    assert_eq!(json["presence"], "no_stabilizer", "в JSON отметка «нет стабилизатора»");
    assert_eq!(json["delta"]["degraded_frames"], 0);
}

#[test]
fn a_stabilizer_that_was_active_only_at_the_end_still_counts_as_present() {
    let window = StabilizerWindow {
        before: snapshot(1, false, [0; 5]),
        at_stop: snapshot(2, true, [0, 5, 0, 0, 0]),
        after: snapshot(3, true, [0, 6, 0, 0, 0]),
    };

    let report = StabilizerReport::of(&window);

    assert_eq!(report.presence, StabilizerPresence::Active);
    assert_eq!(report.delta.frames_at_bounds_limit, 6);
}

#[test]
fn a_restarted_stabilizer_is_flagged_and_the_difference_never_goes_negative() {
    // Стабилизатор пересоздали внутри окна: счётчики начались заново и стали меньше прежних.
    let window = StabilizerWindow {
        before: snapshot(1, true, [10, 100, 7, 4, 30]),
        at_stop: snapshot(2, true, [2, 40, 1, 0, 3]),
        after: snapshot(3, true, [3, 120, 1, 0, 4]),
    };

    let report = StabilizerReport::of(&window);

    assert!(report.counters_restarted, "счётчик стал меньше — перезапуск виден");
    assert_eq!(report.delta.degraded_frames, 0, "насыщающая разность, не переполнение");
    assert_eq!(
        report.delta.frames_at_bounds_limit, 20,
        "счётчик, который не падал, считается как обычно"
    );
    assert_eq!(report.delta_until_stop, StabilizerCounters::default());
}

#[test]
fn a_counter_that_stays_still_while_another_grows_is_flagged_by_nothing() {
    let window = StabilizerWindow {
        before: snapshot(1, true, [5, 5, 5, 5, 5]),
        at_stop: snapshot(2, true, [5, 5, 5, 5, 5]),
        after: snapshot(3, true, [5, 5, 5, 5, 9]),
    };

    let report = StabilizerReport::of(&window);

    assert!(!report.counters_restarted, "равные счётчики не перезапуск");
    assert_eq!(report.delta.frames_with_fallback_metadata, 4);
    assert_eq!(report.delta.degraded_frames, 0);
}

#[test]
fn the_recorder_gives_the_window_only_when_both_the_press_and_the_stop_were_taken() {
    let mut recorder = StabilizerWindowRecorder::default();
    assert_eq!(recorder.finish(snapshot(3, true, [0; 5])), None, "нажатия не снимали");

    recorder.note_record_pressed(snapshot(1, true, [1, 0, 0, 0, 0]));
    assert_eq!(recorder.finish(snapshot(3, true, [0; 5])), None, "остановку не снимали");

    recorder.note_record_pressed(snapshot(1, true, [1, 0, 0, 0, 0]));
    recorder.note_stop_due(snapshot(2, true, [2, 0, 0, 0, 0]));
    let window = recorder
        .finish(snapshot(3, true, [4, 0, 0, 0, 0]))
        .expect("все три снимка есть");
    assert_eq!(
        [
            window.before.counters.degraded_frames,
            window.at_stop.counters.degraded_frames,
            window.after.counters.degraded_frames
        ],
        [1, 2, 4],
        "снимки легли по своим местам"
    );
    assert_eq!(
        recorder.finish(snapshot(4, true, [0; 5])),
        None,
        "итог отдаётся один раз, копилка пуста"
    );
}

#[test]
fn the_shape_of_the_report_section_is_stable() {
    let window = StabilizerWindow {
        before: snapshot(100, true, [1, 2, 3, 4, 5]),
        at_stop: snapshot(200, true, [2, 3, 4, 5, 6]),
        after: StabilizerSnapshot::at(reading(true, [3, 4, 5, 6, 7]), None),
    };

    let json = serde_json::to_value(StabilizerReport::of(&window)).expect("раздел сериализуется");

    assert_eq!(
        json["before"],
        json!({
            "boottime_ns": 100, "active": true, "degraded_frames": 1, "frames_at_bounds_limit": 2,
            "frames_at_horizon_limit": 3, "frames_without_vertical_reference": 4, "frames_with_fallback_metadata": 5
        })
    );
    assert!(
        json["after"].get("boottime_ns").is_none(),
        "часы не прочитались — поля времени нет, а не нуль"
    );
    assert_eq!(json["delta"]["frames_with_fallback_metadata"], 2);
    assert_eq!(json["presence"], "active");
    assert_eq!(json["counters_restarted"], false);
    assert!(
        json["binding"]
            .as_str()
            .is_some_and(|text| text.contains("CLOCK_BOOTTIME")),
        "привязка снимков описана"
    );
}
