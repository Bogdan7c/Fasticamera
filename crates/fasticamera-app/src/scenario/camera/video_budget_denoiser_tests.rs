//! Тесты счётчиков шумодава за окно записи: показание берёт каждый счётчик из своего поля статуса рендера, разность
//! и перезапуск считаются верно, «шумодава нет» говорится явно, форма раздела в JSON устойчива, а путь «статус
//! рендера → срез `MeasureObs` → отчёт» проходит целиком.

use denoise_model::ViewfinderPolicyState;
use isp_vulkan::viewfinder::IspStageSet;
use render_loop::video_zoom_plan::PlanKind;
use render_loop::viewfinder::{
    HeadroomBenchDiagnostics, StatisticsDiagnostics, VideoZoomPlanDiagnostics, ViewfinderColorSpace,
    ViewfinderDiagnostics, ViewfinderExtent, ViewfinderGpuTimes, ViewfinderPainter, ViewfinderStorage,
    WhiteBalanceDiagnostics,
};
use serde_json::json;
use std::time::Duration;

use super::super::video_budget_obs::MeasureObs;
use super::super::video_budget_report::build_report;
use super::super::video_budget_test_support::{clean_measurement, denoiser_reading, input_for, known_denoiser_window};
use super::*;
use crate::gpu_services::{RenderObservation, ValidationState};
use crate::gpu_test_support::presenting_status;
use crate::video_budget_config::VideoBudgetPlan;

fn snapshot(boottime_ns: i64, counters: [u64; 10]) -> DenoiserSnapshot {
    DenoiserSnapshot::at(denoiser_reading(counters), Some(boottime_ns))
}

/// Видоискатель с известными счётчиками шумодава: у каждого свои, различимые числа (перепутанное поле даст не то
/// число), плюс «соседские» счётчики, которые в раздел попасть не должны.
fn viewfinder_with_counters(
    effective_mode: ViewfinderDenoiseMode,
    zoom_plan_switches: Option<u64>,
) -> ViewfinderDiagnostics {
    let mut viewfinder = ViewfinderDiagnostics {
        painter: ViewfinderPainter::Isp,
        mosaic_path: Default::default(),
        preview_scale: Default::default(),
        placement: render_loop::viewfinder::EffectivePlacement::Configured(
            render_loop::config::ViewfinderPlacement::default(),
        ),
        stages: IspStageSet::ALL,
        look: std::sync::Arc::new(look_contract::LookSettings::NEUTRAL),
        tone_base: look_contract::ToneBaseModel::Agx,
        scopes: Default::default(),
        gpu_work_suppression: render_loop::viewfinder::GpuWorkSuppression::NONE,
        pipeline_variants: Default::default(),
        display_color_space: Some(ViewfinderColorSpace::DisplayP3),
        storage: Some(ViewfinderStorage::TenBitUnorm),
        output_extent: Some(ViewfinderExtent {
            width: 1440,
            height: 1080,
        }),
        gpu_time: ViewfinderGpuTimes::default(),
        counters: Default::default(),
        headroom: HeadroomBenchDiagnostics::default(),
        white_balance: WhiteBalanceDiagnostics::idle(),
        auto_exposure: None,
        statistics: None::<StatisticsDiagnostics>,
        ui_overlay: render_loop::ui_overlay::UiOverlayDiagnostics::default(),
        continuity: Default::default(),
        video_probe: Default::default(),
        denoise: Default::default(),
    };
    viewfinder.counters.params_resolved = 20;
    viewfinder.counters.frames_processed = 9_999;
    let denoise = &mut viewfinder.denoise;
    denoise.effective_mode = effective_mode;
    denoise.policy_state = ViewfinderPolicyState::DaylightBypass;
    denoise.frames_folded = 11;
    denoise.frames_restarted = 12;
    denoise.frames_grid_carried = 13;
    denoise.frames_motion_unavailable = 14;
    denoise.soft_rebases = 15;
    denoise.gpu_fallback_resets = 16;
    denoise.keyframe_promotions = 17;
    denoise.translation_fallbacks = 18;
    denoise.frames_bypassed_no_noise = 7_777;
    denoise.frames_bypassed_burst = 8_888;
    viewfinder.video_probe.video_zoom_plan = zoom_plan_switches.map(|switches| VideoZoomPlanDiagnostics {
        kind: PlanKind::Sharp,
        downscale_step: 1.0,
        switches,
    });
    viewfinder
}

#[test]
fn the_reading_takes_every_counter_of_the_render_status_into_its_own_field() {
    let viewfinder = viewfinder_with_counters(ViewfinderDenoiseMode::Bilateral5x5, Some(19));

    let reading = DenoiserReading::of(
        &viewfinder.denoise,
        &viewfinder.counters,
        &viewfinder.video_probe,
        Duration::from_millis(250),
    );

    assert_eq!(
        reading.counters,
        DenoiserCounters {
            frames_folded: 11,
            frames_restarted: 12,
            frames_grid_carried: 13,
            frames_motion_unavailable: 14,
            soft_rebases: 15,
            gpu_fallback_resets: 16,
            keyframe_promotions: 17,
            translation_fallbacks: 18,
            zoom_plan_switches: Some(19),
            params_resolved: 20,
        },
        "каждый счётчик из своего поля; соседние (байпасы, кадры ISP) в раздел не попали"
    );
    assert!(reading.active, "режим не Off — шумодав работает");
    assert_eq!(reading.effective_mode, ViewfinderDenoiseMode::Bilateral5x5);
    assert_eq!(reading.policy_state, DenoisePolicyState::DaylightBypass);
    assert!(reading.zoom_plan_present);
}

#[test]
fn a_disabled_denoiser_or_a_missing_zoom_probe_is_reported_as_absent_not_as_zero_facts() {
    let off = viewfinder_with_counters(ViewfinderDenoiseMode::Off, None);

    let reading = DenoiserReading::of(
        &off.denoise,
        &off.counters,
        &off.video_probe,
        Duration::from_millis(250),
    );

    assert!(!reading.active, "эффективный режим Off — шумодава нет");
    assert_eq!(reading.effective_mode, ViewfinderDenoiseMode::Off);
    assert!(
        !reading.zoom_plan_present,
        "пробы плана зума нет — об этом сказано флагом"
    );
    assert_eq!(
        reading.counters.zoom_plan_switches, None,
        "пробы нет — счётчика нет, а не 0"
    );
    assert_eq!(
        reading.counters.params_resolved, 20,
        "параметры кадра от шумодава не зависят и остаются фактом"
    );
    let default = DenoiserReading::default();
    assert!(!default.active && !default.zoom_plan_present);
    assert_eq!(default.effective_mode, ViewfinderDenoiseMode::Off);
}

#[test]
fn the_report_holds_the_difference_of_the_snapshots_per_counter_and_ignores_what_came_before_the_window() {
    let report = DenoiserReport::of(&known_denoiser_window());

    assert_eq!(report.presence, DenoiserPresence::Active);
    assert_eq!(
        report.delta,
        DenoiserCounters {
            frames_folded: 60,
            frames_restarted: 5,
            frames_grid_carried: 2,
            frames_motion_unavailable: 2,
            soft_rebases: 4,
            gpu_fallback_resets: 1,
            keyframe_promotions: 2,
            translation_fallbacks: 1,
            zoom_plan_switches: Some(2),
            params_resolved: 12,
        },
        "разность к сохранению файла: after - before, каждый счётчик свой"
    );
    assert_eq!(
        report.delta_until_stop,
        DenoiserCounters {
            frames_folded: 50,
            frames_restarted: 4,
            frames_grid_carried: 2,
            frames_motion_unavailable: 1,
            soft_rebases: 3,
            gpu_fallback_resets: 1,
            keyframe_promotions: 2,
            translation_fallbacks: 1,
            zoom_plan_switches: Some(1),
            params_resolved: 10,
        },
        "разность до остановки: at_stop - before, без хвоста стопа"
    );
    assert!(!report.counters_restarted);
    assert_eq!(report.before.boottime_ns, Some(5_000_000_000));
    assert_eq!(
        report.after.counters.frames_folded, 1_060,
        "сами снимки лежат в отчёте целиком"
    );
}

#[test]
fn a_counter_going_backwards_is_flagged_as_a_restart_for_each_of_the_ten_counters() {
    // Каждый из десяти счётчиков по очереди «обнуляется» к концу окна: перезапуск должен быть замечен у любого.
    for index in 0..10 {
        let mut after = [100_u64; 10];
        after[index] = 3;
        let window = DenoiserWindow {
            before: snapshot(1, [50; 10]),
            at_stop: snapshot(2, [60; 10]),
            after: snapshot(3, after),
        };

        let report = DenoiserReport::of(&window);

        assert!(
            report.counters_restarted,
            "счётчик №{index} стал меньше, а перезапуск не замечен"
        );
        assert_eq!(
            report.delta,
            DenoiserCounters {
                frames_folded: if index == 0 { 0 } else { 50 },
                params_resolved: if index == 9 { 0 } else { 50 },
                ..report.delta
            },
            "счётчик №{index}: разность насыщающая (не отрицательная), остальные считаются как обычно"
        );
    }
}

#[test]
fn a_restart_before_stop_alone_is_enough_to_flag_the_window() {
    // До остановки счётчик ещё не упал относительно `before`... а вот `at_stop` уже ниже: перезапуск внутри окна.
    let window = DenoiserWindow {
        before: snapshot(1, [50; 10]),
        at_stop: snapshot(2, [10; 10]),
        after: snapshot(3, [90; 10]),
    };

    let report = DenoiserReport::of(&window);

    assert!(report.counters_restarted);
    assert_eq!(
        report.delta_until_stop,
        DenoiserCounters {
            zoom_plan_switches: Some(0),
            ..DenoiserCounters::default()
        },
        "насыщение до нуля, без паники"
    );
    assert_eq!(report.delta.frames_folded, 40);
}

#[test]
fn without_a_denoiser_the_section_says_so_and_the_zoom_probe_absence_is_visible_in_every_snapshot() {
    let absent = |boottime_ns: i64| DenoiserSnapshot::at(DenoiserReading::default(), Some(boottime_ns));
    let window = DenoiserWindow {
        before: absent(1),
        at_stop: absent(2),
        after: absent(3),
    };

    let report = DenoiserReport::of(&window);

    assert_eq!(report.presence, DenoiserPresence::NoDenoiser);
    assert!(!report.counters_restarted);
    let json = serde_json::to_value(report).expect("раздел сериализуется");
    assert_eq!(json["presence"], "no_denoiser", "в JSON отметка «нет шумодава»");
    for snapshot in ["before", "at_stop", "after"] {
        assert_eq!(json[snapshot]["active"], false, "{snapshot}: шумодав не работал");
        assert_eq!(json[snapshot]["effective_mode"], "off", "{snapshot}");
        assert_eq!(
            json[snapshot]["zoom_plan_present"], false,
            "{snapshot}: нулевой счётчик плана зума не выдан за факт"
        );
    }
}

#[test]
fn a_denoiser_that_was_active_only_at_the_end_still_counts_as_present() {
    let window = DenoiserWindow {
        before: DenoiserSnapshot::at(DenoiserReading::default(), Some(1)),
        at_stop: snapshot(2, [5, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        after: snapshot(3, [6, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    };

    let report = DenoiserReport::of(&window);

    assert_eq!(report.presence, DenoiserPresence::Active);
    assert_eq!(report.delta.frames_folded, 6);
}

#[test]
fn the_window_recorder_gives_the_window_only_when_press_and_stop_were_both_snapshotted() {
    let mut recorder = DenoiserWindowRecorder::default();
    assert_eq!(recorder.finish(snapshot(3, [3; 10])), None, "ничего не снимали");
    recorder.note_record_pressed(snapshot(1, [1; 10]));
    assert_eq!(
        recorder.finish(snapshot(3, [3; 10])),
        None,
        "нет снимка перед остановкой"
    );

    let mut recorder = DenoiserWindowRecorder::default();
    recorder.note_record_pressed(snapshot(1, [1; 10]));
    recorder.note_stop_due(snapshot(2, [2; 10]));
    let window = recorder.finish(snapshot(3, [3; 10])).expect("окно собрано");

    assert_eq!(window.before.counters.frames_folded, 1);
    assert_eq!(window.at_stop.counters.frames_folded, 2);
    assert_eq!(window.after.counters.frames_folded, 3);
    assert_eq!(
        recorder.finish(snapshot(4, [4; 10])),
        None,
        "снимки выданы один раз: следующая запись начинает с чистого листа"
    );
}

#[test]
fn the_report_section_has_exactly_the_keys_the_pc_tool_reads() {
    let json = serde_json::to_value(DenoiserReport::of(&known_denoiser_window())).expect("json");

    let object = json.as_object().expect("раздел — объект");
    let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "after",
            "at_stop",
            "before",
            "binding",
            "counters_max_age_ms",
            "counters_restarted",
            "delta",
            "delta_until_stop",
            "presence"
        ]
    );
    let mut snapshot_keys: Vec<_> = object["before"]
        .as_object()
        .expect("снимок")
        .keys()
        .map(String::as_str)
        .collect();
    snapshot_keys.sort_unstable();
    assert_eq!(
        snapshot_keys,
        [
            "active",
            "boottime_ns",
            "effective_mode",
            "frames_folded",
            "frames_grid_carried",
            "frames_motion_unavailable",
            "frames_restarted",
            "gpu_fallback_resets",
            "keyframe_promotions",
            "params_resolved",
            "policy_state",
            "soft_rebases",
            "translation_fallbacks",
            "zoom_plan_present",
            "zoom_plan_switches"
        ]
    );
    assert_eq!(
        object["delta"],
        json!({
            "frames_folded": 60, "frames_restarted": 5, "frames_grid_carried": 2, "frames_motion_unavailable": 2,
            "soft_rebases": 4, "gpu_fallback_resets": 1, "keyframe_promotions": 2, "translation_fallbacks": 1,
            "zoom_plan_switches": 2, "params_resolved": 12
        })
    );
    assert_eq!(
        object["counters_max_age_ms"], 0,
        "снимки известных чисел сняты без отставания статуса: окно давности 0"
    );
    assert_eq!(object["before"]["effective_mode"], "chroma_only_half_res3x3");
    assert_eq!(object["before"]["policy_state"], "active");
}

#[test]
fn the_whole_report_carries_the_denoiser_section_and_skips_it_when_the_recording_never_reached_the_file() {
    let json =
        serde_json::to_value(build_report(input_for(VideoBudgetPlan::default(), clean_measurement()))).expect("json");
    assert_eq!(json["denoiser"]["presence"], "active");
    assert_eq!(json["denoiser"]["delta"]["frames_folded"], 60);
    assert_eq!(json["denoiser"]["delta_until_stop"]["params_resolved"], 10);

    let without_recording = build_report(crate::scenario::camera::video_budget_report::ReportInput {
        measurement: None,
        ..input_for(VideoBudgetPlan::default(), clean_measurement())
    });
    assert!(
        without_recording.denoiser.is_none(),
        "нет итога записи — нет и раздела, а не нулевой раздел"
    );
    let json = serde_json::to_value(without_recording).expect("json");
    assert!(json.get("denoiser").is_none(), "ключа нет вовсе");
}

#[test]
fn a_fake_render_status_goes_all_the_way_from_the_status_to_the_report_json() {
    // Статус рендера в начале, в конце и после «хвоста»: те же поля, что рендер публикует на самом деле.
    let mut statuses = Vec::new();
    for (folded, switches) in [(100_u64, 1_u64), (160, 2), (165, 2)] {
        let mut viewfinder = viewfinder_with_counters(ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3, Some(switches));
        viewfinder.denoise.frames_folded = folded;
        let mut status = presenting_status();
        status.backend.viewfinder = Some(viewfinder);
        statuses.push(RenderObservation::Live {
            status: Box::new(status),
            validation: ValidationState::Disabled,
        });
    }
    let readings: Vec<_> = statuses
        .iter()
        .map(|observation| MeasureObs::from_render(observation).expect("срез есть").denoiser)
        .collect();

    let mut recorder = DenoiserWindowRecorder::default();
    recorder.note_record_pressed(DenoiserSnapshot::at(readings[0], Some(1_000_000_000)));
    recorder.note_stop_due(DenoiserSnapshot::at(readings[1], Some(3_000_000_000)));
    let window = recorder
        .finish(DenoiserSnapshot::at(readings[2], Some(3_500_000_000)))
        .expect("окно");
    let json = serde_json::to_value(DenoiserReport::of(&window)).expect("json");

    assert_eq!(json["presence"], "active");
    assert_eq!(json["delta"]["frames_folded"], 65);
    assert_eq!(json["delta_until_stop"]["frames_folded"], 60);
    assert_eq!(json["delta"]["zoom_plan_switches"], 1);
    assert_eq!(json["before"]["policy_state"], "daylight_bypass");
    assert_eq!(
        json["before"]["boottime_ns"], 1_000_000_000_i64,
        "время тика доехало до отчёта"
    );
    // Рендер недоступен — среза нет, и «нулевого шумодава» никто не выдумывает.
    let unavailable = RenderObservation::Unavailable {
        reason: "нет рендера".to_owned(),
    };
    assert!(MeasureObs::from_render(&unavailable).is_none());
}

/// Проба плана зума разоружается на остановке: после Stop `zoom_plan_switches` отсутствует. Раньше это 0, и разность
/// «0 меньше, чем до нажатия» объявляла перезапуск счётчика всякий раз, когда переключение случилось до Record.
#[test]
fn a_zoom_probe_disarmed_at_stop_is_absent_not_zero_and_is_not_a_counter_restart() {
    let armed = |boottime_ns: i64, switches: u64| {
        let mut reading = denoiser_reading([100, 0, 0, 0, 0, 0, 0, 0, switches, 5]);
        reading.counters_max_age_ms = 250;
        DenoiserSnapshot::at(reading, Some(boottime_ns))
    };
    let mut disarmed_reading = denoiser_reading([140, 0, 0, 0, 0, 0, 0, 0, 0, 9]);
    disarmed_reading.zoom_plan_present = false;
    disarmed_reading.counters.zoom_plan_switches = None;
    disarmed_reading.counters_max_age_ms = 250;
    let window = DenoiserWindow {
        // До Record уже было 3 переключения плана; к Stop стало 4; на сохранении файла проба разоружена.
        before: armed(1, 3),
        at_stop: armed(2, 4),
        after: DenoiserSnapshot::at(disarmed_reading, Some(3)),
    };

    let report = DenoiserReport::of(&window);

    assert!(
        !report.counters_restarted,
        "отсутствие пробы после Stop — не перезапуск счётчика"
    );
    assert_eq!(
        report.delta.zoom_plan_switches, None,
        "разность с отсутствующим значением отсутствует"
    );
    assert_eq!(
        report.delta_until_stop.zoom_plan_switches,
        Some(1),
        "до остановки проба была: разность настоящая"
    );
    assert_eq!(
        report.delta.frames_folded, 40,
        "остальные счётчики считаются как обычно"
    );
    assert_eq!(report.delta.params_resolved, 4);
    let json = serde_json::to_value(report).expect("json");
    assert!(
        json["after"]["zoom_plan_switches"].is_null() && json["after"].get("zoom_plan_switches").is_some(),
        "ключ остаётся (набор ключей постоянен), значение null: {}",
        json["after"]
    );
    assert!(json["delta"]["zoom_plan_switches"].is_null());
    assert_eq!(json["delta_until_stop"]["zoom_plan_switches"], 1);
    assert_eq!(json["counters_max_age_ms"], 250);
    assert_eq!(json["after"]["zoom_plan_present"], false);
}

/// Настоящий перезапуск счётчика плана зума (оба значения есть, стало меньше) по-прежнему замечается.
#[test]
fn a_zoom_counter_going_backwards_while_the_probe_is_present_is_still_a_restart() {
    let reading_with = |switches: u64| denoiser_reading([100, 0, 0, 0, 0, 0, 0, 0, switches, 5]);
    let window = DenoiserWindow {
        before: DenoiserSnapshot::at(reading_with(7), Some(1)),
        at_stop: DenoiserSnapshot::at(reading_with(1), Some(2)),
        after: DenoiserSnapshot::at(reading_with(2), Some(3)),
    };

    let report = DenoiserReport::of(&window);

    assert!(report.counters_restarted);
    assert_eq!(
        report.delta_until_stop.zoom_plan_switches,
        Some(0),
        "насыщение, без паники"
    );
}

/// Окно давности счётчиков отчёта берётся из периода опроса диагностики рендера, а не из числа в сценарии: показание
/// из статуса несёт ровно умолчание конфига рендера, а отчёт — наибольшее по снимкам.
#[test]
fn the_counters_max_age_comes_from_the_render_poll_interval_and_the_report_takes_the_largest_of_the_snapshots() {
    let observation = {
        let mut status = presenting_status();
        status.backend.viewfinder = Some(viewfinder_with_counters(
            ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
            Some(1),
        ));
        RenderObservation::Live {
            status: Box::new(status),
            validation: ValidationState::Disabled,
        }
    };
    let reading = MeasureObs::from_render(&observation).expect("срез есть").denoiser;
    assert_eq!(
        reading.counters_max_age_ms,
        u64::try_from(
            render_loop::config::RenderLoopConfig::default()
                .diagnostics_poll_interval()
                .as_millis()
        )
        .expect("мс помещаются в u64"),
        "давность — период опроса диагностики рендера по умолчанию"
    );
    assert_eq!(reading.counters_max_age_ms, 250);

    let mut older = reading;
    older.counters_max_age_ms = 1_000;
    let window = DenoiserWindow {
        before: DenoiserSnapshot::at(reading, Some(1)),
        at_stop: DenoiserSnapshot::at(older, Some(2)),
        after: DenoiserSnapshot::at(reading, Some(3)),
    };
    assert_eq!(DenoiserReport::of(&window).counters_max_age_ms, 1_000);
}
