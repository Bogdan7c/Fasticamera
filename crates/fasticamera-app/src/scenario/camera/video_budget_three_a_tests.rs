//! Тесты счётчиков автоматики 3A за окно записи: показание собирается из настоящих источников (счётчики AE и белого
//! рендера, статус движка, диагностика бэкенда камеры), разность и признаки перезапуска считаются по источникам,
//! отсутствие нашего AE не путается с нулём, форма раздела в JSON устойчива.

use camera_android::BackendDiagnostics;
use serde_json::json;

use super::*;

/// Период опроса диагностики, который сценарий приписывает рендер-счётчикам в этих тестах.
const POLL: Duration = Duration::from_millis(250);

/// Итоги с заданным числом принятых замеров нашего AE и результатов движка; остальное нулевое.
fn totals(accepted: Option<u64>, results_observed: u64) -> ThreeATotals {
    ThreeATotals {
        auto_exposure: accepted.map(|accepted| AutoExposureTotals {
            accepted,
            ..AutoExposureTotals::default()
        }),
        engine: EngineTotals {
            results_observed,
            ..EngineTotals::default()
        },
        ..ThreeATotals::default()
    }
}

fn snapshot(boottime_ns: i64, totals: ThreeATotals) -> ThreeASnapshot {
    ThreeASnapshot::at(
        ThreeAReading {
            totals,
            ..ThreeAReading::default()
        },
        Some(boottime_ns),
    )
}

#[test]
fn the_reading_takes_every_source_into_its_own_group_and_the_period_into_the_state() {
    let ae_counters = AutoExposureCounters {
        accepted: 40,
        skipped_no_exposure_stamp: 3,
        point_obsolete_published: 2,
        ..AutoExposureCounters::default()
    };
    let schedule = StatisticsDiagnostics {
        every_n_frames: 7,
        requested: 50,
        skipped_by_period: 300,
    };
    let mut white = WhiteBalanceDiagnostics::idle();
    white.answers_published = 5;
    white.unconvertible_targets = 1;
    let mut engine = ThreeAStatus::initial();
    engine.counters.results_observed = 900;
    engine.counters.points_released = 4;
    engine.white.stale_answers = 6;
    engine.white.follow.asked = 11;
    engine.white.follow.moved = 8;
    let backend = BackendDiagnostics::new(4);
    backend.record_lost_exposure_stamp();
    backend.record_lost_exposure_stamp();
    backend.record_replaced_repeating_result();

    let reading = ThreeAReading::of_render(Some(&ae_counters), Some(&schedule), &white, POLL)
        .with_backend(&engine, &backend.snapshot());

    let ae = reading.totals.auto_exposure.expect("наш AE включён");
    assert_eq!(
        (ae.accepted, ae.skipped_no_exposure_stamp, ae.point_obsolete_published),
        (40, 3, 2)
    );
    assert_eq!(
        reading.totals.statistics,
        Some(StatisticsTotals {
            requested: 50,
            skipped_by_period: 300
        }),
        "период в счётчики не идёт"
    );
    assert_eq!(reading.state.metering_every_n_frames, Some(7), "период — состояние");
    assert_eq!(reading.totals.white_render.answers_published, 5);
    assert_eq!(reading.totals.white_render.unconvertible_targets, 1);
    assert_eq!(reading.totals.engine.results_observed, 900);
    assert_eq!(reading.totals.engine.points_released, 4);
    assert_eq!(
        reading.totals.white_engine,
        WhiteEngineTotals {
            stale_answers: 6,
            follow_asked: 11,
            follow_moved: 8
        }
    );
    assert_eq!(reading.totals.android.lost_exposure_stamps, 2);
    assert_eq!(reading.totals.android.results_of_replaced_repeating, 1);
    assert_eq!(
        reading.totals.android.evicted_request_origins, 0,
        "соседний счётчик не тронут"
    );
    assert_eq!(reading.render_max_age_ms, 250);
}

#[test]
fn without_our_ae_the_render_groups_are_absent_not_zero_and_the_other_sources_still_count() {
    let white = WhiteBalanceDiagnostics::idle();
    let mut engine = ThreeAStatus::initial();
    engine.counters.results_observed = 12;

    let reading = ThreeAReading::of_render(None, None, &white, POLL)
        .with_backend(&engine, &BackendDiagnostics::new(4).snapshot());

    assert_eq!(
        reading.totals.auto_exposure, None,
        "диагностики AE нет — значения нет, а не 0"
    );
    assert_eq!(reading.totals.statistics, None);
    assert_eq!(reading.state.metering_every_n_frames, None);
    assert_eq!(
        reading.totals.engine.results_observed, 12,
        "движок от нашего AE не зависит"
    );
}

#[test]
fn with_backend_keeps_the_render_part_untouched() {
    let ae_counters = AutoExposureCounters {
        accepted: 9,
        ..AutoExposureCounters::default()
    };
    let render_only = ThreeAReading::of_render(Some(&ae_counters), None, &WhiteBalanceDiagnostics::idle(), POLL);

    let completed = render_only.with_backend(&ThreeAStatus::initial(), &BackendDiagnostics::new(4).snapshot());

    assert_eq!(completed.totals.auto_exposure, render_only.totals.auto_exposure);
    assert_eq!(completed.totals.white_render, render_only.totals.white_render);
    assert_eq!(completed.render_max_age_ms, render_only.render_max_age_ms);
}

#[test]
fn the_report_holds_the_difference_of_the_snapshots_per_counter_and_ignores_what_came_before_the_window() {
    let window = ThreeAWindow {
        before: snapshot(5_000_000_000, totals(Some(100), 1_000)),
        at_stop: snapshot(65_000_000_000, totals(Some(140), 1_060)),
        after: snapshot(65_400_000_000, totals(Some(148), 1_066)),
    };

    let report = ThreeAReport::of(&window);

    assert_eq!(report.presence, ThreeAPresence::OwnAutoExposure);
    assert_eq!(report.delta.auto_exposure.expect("есть").accepted, 48);
    assert_eq!(report.delta_until_stop.auto_exposure.expect("есть").accepted, 40);
    assert_eq!(report.delta.engine.results_observed, 66);
    assert_eq!(report.delta_until_stop.engine.results_observed, 60);
    assert_eq!(report.counters_restarted, ThreeARestarts::default());
}

#[test]
fn a_restart_of_one_source_is_flagged_for_that_source_only() {
    // Сессия показа пересоздана (смена камеры): счётчики AE на рендере обнулились, движок и бэкенд идут дальше.
    let window = ThreeAWindow {
        before: snapshot(1, totals(Some(100), 1_000)),
        at_stop: snapshot(2, totals(Some(5), 1_050)),
        after: snapshot(3, totals(Some(9), 1_060)),
    };

    let report = ThreeAReport::of(&window);

    assert!(report.counters_restarted.render_auto_exposure);
    assert!(!report.counters_restarted.engine, "движок не перезапускался");
    assert!(!report.counters_restarted.android);
    assert!(!report.counters_restarted.render_white);
    assert_eq!(
        report.delta.auto_exposure.expect("есть").accepted,
        0,
        "разность насыщающая, а не отрицательная"
    );
    assert_eq!(
        report.delta.engine.results_observed, 60,
        "честный источник считается как обычно"
    );
}

#[test]
fn a_restart_of_the_engine_is_flagged_for_the_engine_through_either_of_its_groups() {
    let mut before = totals(None, 10);
    before.white_engine.follow_asked = 50;
    let mut after = totals(None, 20);
    after.white_engine.follow_asked = 2;
    let window = ThreeAWindow {
        before: snapshot(1, before),
        at_stop: snapshot(2, after),
        after: snapshot(3, after),
    };

    let report = ThreeAReport::of(&window);

    assert!(
        report.counters_restarted.engine,
        "счётчики слежения упали — движок перезапущен"
    );
    assert!(!report.counters_restarted.render_auto_exposure);
}

#[test]
fn a_counter_that_is_absent_in_one_snapshot_gives_no_difference_and_no_restart() {
    // Наш AE появился уже в окне записи (включили на ходу): в `before` его нет.
    let window = ThreeAWindow {
        before: snapshot(1, totals(None, 100)),
        at_stop: snapshot(2, totals(Some(30), 160)),
        after: snapshot(3, totals(Some(33), 170)),
    };

    let report = ThreeAReport::of(&window);

    assert_eq!(report.presence, ThreeAPresence::OwnAutoExposure);
    assert_eq!(report.delta.auto_exposure, None, "базы нет — разности нет, а не 33");
    assert!(
        !report.counters_restarted.render_auto_exposure,
        "отсутствие не читается как перезапуск"
    );
    assert_eq!(report.delta.engine.results_observed, 70);
}

#[test]
fn a_run_without_our_ae_reports_it_and_keeps_the_other_sources() {
    let window = ThreeAWindow {
        before: snapshot(1, totals(None, 100)),
        at_stop: snapshot(2, totals(None, 130)),
        after: snapshot(3, totals(None, 140)),
    };

    let report = ThreeAReport::of(&window);

    assert_eq!(report.presence, ThreeAPresence::NoOwnAutoExposure);
    assert_eq!(report.delta.auto_exposure, None);
    assert_eq!(report.delta.engine.results_observed, 40);
}

#[test]
fn the_state_is_in_the_snapshots_but_never_in_the_difference() {
    let mut before = ThreeAReading::default();
    before.state.metering_every_n_frames = Some(4);
    let mut after = ThreeAReading::default();
    after.state.metering_every_n_frames = Some(1);
    let window = ThreeAWindow {
        before: ThreeASnapshot::at(before, Some(1)),
        at_stop: ThreeASnapshot::at(after, Some(2)),
        after: ThreeASnapshot::at(after, Some(3)),
    };

    let report = ThreeAReport::of(&window);

    assert_eq!(report.before.state.metering_every_n_frames, Some(4));
    assert_eq!(
        report.after.state.metering_every_n_frames,
        Some(1),
        "смена частоты на ходу видна в снимках"
    );
    let json = serde_json::to_value(report.delta).expect("сериализуется");
    assert!(json.get("state").is_none(), "в разности состояния нет: {json}");
}

#[test]
fn the_render_age_is_the_largest_of_the_three_snapshots_and_the_engine_age_is_not_measured() {
    let aged = |age_ms: u64| {
        ThreeASnapshot::at(
            ThreeAReading {
                render_max_age_ms: age_ms,
                ..ThreeAReading::default()
            },
            None,
        )
    };
    let window = ThreeAWindow {
        before: aged(100),
        at_stop: aged(500),
        after: aged(250),
    };

    let report = ThreeAReport::of(&window);

    assert_eq!(report.counters_max_age_ms.render, 500);
    assert_eq!(report.counters_max_age_ms.engine, None);
    assert_eq!(report.counters_max_age_ms.android, 0);
}

#[test]
fn the_recorder_finishes_only_when_both_the_press_and_the_stop_were_snapshotted() {
    let mut recorder = ThreeAWindowRecorder::default();
    assert_eq!(recorder.finish(ThreeASnapshot::default()), None, "ничего не снимали");
    recorder.note_record_pressed(snapshot(1, totals(Some(1), 1)));
    assert_eq!(recorder.finish(ThreeASnapshot::default()), None, "остановки не было");

    recorder.note_record_pressed(snapshot(1, totals(Some(1), 1)));
    recorder.note_stop_due(snapshot(2, totals(Some(2), 2)));
    let window = recorder
        .finish(snapshot(3, totals(Some(3), 3)))
        .expect("все три снимка есть");

    assert_eq!(window.before.boottime_ns, Some(1));
    assert_eq!(window.at_stop.boottime_ns, Some(2));
    assert_eq!(window.after.boottime_ns, Some(3));
}

#[test]
fn the_section_json_has_the_agreed_shape() {
    let report = serde_json::to_value(ThreeAReport::of(&known_window_for_json())).expect("сериализуется");

    assert_eq!(report["presence"], "own_auto_exposure");
    // Снимок: время, счётчики шести групп плоско и состояние.
    let before = &report["before"];
    assert_eq!(before["boottime_ns"], 5_000_000_000_i64);
    assert_eq!(before["auto_exposure"]["accepted"], 100);
    assert_eq!(before["statistics"]["requested"], 400);
    assert_eq!(before["engine"]["results_observed"], 1_000);
    assert_eq!(before["android"]["lost_exposure_stamps"], 0);
    assert_eq!(before["white_render"]["answers_published"], 0);
    assert_eq!(before["white_engine"]["follow_asked"], 0);
    assert_eq!(before["state"]["metering_every_n_frames"], 4);
    assert_eq!(before["state"]["white_follow"]["kind"], "off");
    assert!(
        before.get("render_max_age_ms").is_none(),
        "давность — поле раздела, а не снимка"
    );
    // Разности: те же группы, без времени и состояния.
    assert_eq!(report["delta"]["auto_exposure"]["accepted"], 48);
    assert_eq!(report["delta_until_stop"]["engine"]["results_observed"], 60);
    assert_eq!(report["delta"]["android"]["lost_exposure_stamps"], 1);
    assert_eq!(report["delta"]["statistics"]["requested"], 48 * 4);
    assert_eq!(report["delta"]["white_render"]["answers_published"], 0);
    assert_eq!(report["delta"]["white_engine"]["follow_asked"], 0);
    // Перезапуски и давность — по источникам.
    assert_eq!(
        report["counters_restarted"],
        json!({
            "render_auto_exposure": false,
            "render_statistics": false,
            "render_white": false,
            "engine": false,
            "android": false
        })
    );
    assert_eq!(report["counters_max_age_ms"]["render"], 250);
    assert_eq!(report["counters_max_age_ms"]["engine"], serde_json::Value::Null);
    assert_eq!(report["counters_max_age_ms"]["android"], 0);
    assert!(report["binding"].as_str().is_some_and(|text| text.contains("before:")));
}

#[test]
fn an_absent_group_is_null_in_the_json_not_zero_and_not_missing() {
    let window = ThreeAWindow {
        before: snapshot(1, totals(None, 1)),
        at_stop: snapshot(2, totals(None, 2)),
        after: snapshot(3, totals(None, 3)),
    };

    let report = serde_json::to_value(ThreeAReport::of(&window)).expect("сериализуется");

    assert_eq!(report["presence"], "no_own_auto_exposure");
    assert_eq!(report["delta"]["auto_exposure"], serde_json::Value::Null);
    assert_eq!(report["delta"]["statistics"], serde_json::Value::Null);
    assert_eq!(report["delta_until_stop"]["auto_exposure"], serde_json::Value::Null);
}

fn known_window_for_json() -> ThreeAWindow {
    super::super::video_budget_test_support::known_three_a_window()
}

/// Склеивает элементы стадии подробностей обратно в JSON раздела (так делает и ПК-читатель).
fn merged(items: &[serde_json::Value]) -> serde_json::Value {
    let mut whole = serde_json::Map::new();
    for item in items {
        for (key, value) in item.as_object().expect("элемент — объект") {
            assert!(
                whole.insert(key.clone(), value.clone()).is_none(),
                "ключ {key} в двух элементах"
            );
        }
    }
    serde_json::Value::Object(whole)
}

#[test]
fn the_detail_items_merge_back_into_exactly_the_full_section_with_the_snapshots_and_counters() {
    let report = ThreeAReport::of(&known_window_for_json());

    let items = report.detail_items();

    assert_eq!(items.len(), 6, "мелкие поля и пять крупных элементов");
    assert_eq!(
        merged(&items),
        serde_json::to_value(report).expect("сериализуется"),
        "ничего не урезано"
    );
    let full = merged(&items);
    assert_eq!(
        full["before"]["auto_exposure"]["accepted"], 100,
        "снимки несут счётчики"
    );
    assert_eq!(full["before"]["boottime_ns"], 5_000_000_000_i64);
    assert_eq!(full["delta"]["auto_exposure"]["accepted"], 48);
}

#[test]
fn even_the_worst_section_fits_the_detail_lines_without_a_single_oversized_replacement() {
    use super::super::detail::{DETAIL_LINE_BUDGET_BYTES, pack_items};
    let report = ThreeAReport::of(&super::super::video_budget_test_support::worst_three_a_window());

    let items = report.detail_items();
    let lines = pack_items(items.clone(), DETAIL_LINE_BUDGET_BYTES);

    let packed: Vec<_> = lines.iter().flatten().cloned().collect();
    assert_eq!(
        packed, items,
        "ни один элемент не заменён записью о размере и не потерян"
    );
    assert_eq!(merged(&packed), serde_json::to_value(report).expect("сериализуется"));
    for line in &lines {
        assert!(serde_json::to_string(line).expect("json").len() <= DETAIL_LINE_BUDGET_BYTES);
    }
}
