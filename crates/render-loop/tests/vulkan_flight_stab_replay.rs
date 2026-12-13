//! Повтор стабилизатора на ПК по файлу журнала, снятому НАСТОЯЩИМ стендом с настоящим движением (критерий выхода 5
//! плана flight-recorder на стенде ПК): стабилизатор работал ДОЛЬШЕ предыстории журнала, до записи уткнулся в край (долгая
//! память — смещение ограничителя — перешла в запись), а повтор `stab-replay` по тексту файла (только записи журнала:
//! настройки, кадры, сырые отсчёты гироскопа, память) даёт ту же поправку, что записана.
//!
//! Что доказывается (ПК ↔ ПК: бит в бит, `Tolerances::EXACT`; допуск не ослаблялся):
//! * в трёх режимах (`Standard`, `Action`, `Horizon` с гравитацией) повтор с середины жизни экземпляра совпадает на ВСЕХ
//!   сравнимых кадрах после прогрева;
//! * контроль: тот же журнал без восстановления памяти НЕ совпадает (иначе совпадение ничего не доказывало бы, потому
//!   что память стабилизатора к началу журнала настоящая, а не нулевая);
//! * журнал реально «с середины»: к его началу ограничитель держит смещение после упора, а у Horizon вертикаль известна.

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
mod motion_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use live_orientation_rig::SpecOptions;
use motion_rig::scenario::{DeviceAxis, GyroScenario, MotionTerm, Tilt};
use motion_rig::{JournalStart, RunPlan, StabOutcome, run};
use stab_replay::engine::StartKind;
use stab_replay::journal_reader::parse_journal;
use stab_replay::policy::{MemoryRestore, ReplayPolicy};
use stab_replay::report::ReplayReport;
use stab_replay::run::{ReplayRequest, replay_journal};
use stab_replay::tolerances::Tolerances;
use stab_replay::verdict::Verdict;
use video_contract::{HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity};
use video_stabilization::{StabilizerLongMemory, VideoOrientationHint};

/// Кадров от взвода до нажатия записи: 4 с при 60 к/с, вдвое больше предыстории журнала (2 с у продукта).
const PRE_ROLL_FRAMES: usize = 240;
/// Кадров записи: около 3,3 с.
const RECORDED_FRAMES: usize = 200;
/// Предыстория журнала стенда, мс по часам журнала: кадры стенда идут быстрее реального времени, поэтому она режет
/// предысторию на последние кадры перед записью, как у телефона режут последние секунды.
const PREHISTORY_MS: u64 = 120;
/// Наименьшее смещение ограничителя к началу журнала, которое считается «настоящей долгой памятью», рад (≈ 0,57° — это
/// ≈ 10 px при фокусе 1000 px, на порядки выше шума).
const MIN_HELD_OFFSET_RAD: f64 = 0.01;

fn options(mode: StabilizationMode, horizon_behavior: HorizonBehavior) -> SpecOptions {
    SpecOptions {
        mode,
        look_ahead_frames: 8,
        horizon_behavior,
        orientation: VideoOrientationHint::Landscape0,
        sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
        pan_response: PanResponseCurve::LockedHold,
    }
}

/// Сценарий: рывок на 40° за 0,1 с в начале предыстории, после него камера «замирает» с мелкой высокочастотной дрожью.
///
/// Зачем так. Ограничитель держит смещение окна кадра после упора и возвращает его к центру только вместе с СОБСТВЕННЫМ
/// движением сглаженной траектории быстрее 1°/с. Дрожь `0,2°` на `12 Гц` фильтр режимов гасит почти целиком (остаток
/// ≈ 0,8°/с у самого короткого окна `Standard`), поэтому смещение после рывка остаётся к началу журнала при любой длине
/// предыстории и любой скорости машины, а повтор без памяти телефона расходится на каждом кадре записи. Для Horizon —
/// ещё качание крена гравитацией.
fn scenario(with_gravity: bool) -> GyroScenario {
    let mut scenario = GyroScenario::still()
        .with_motion(
            DeviceAxis::X,
            MotionTerm::Flick {
                total_rad: 40.0_f64.to_radians(),
                starts_at_s: 0.8,
                duration_s: 0.1,
            },
        )
        .with_motion(
            DeviceAxis::X,
            MotionTerm::Shake {
                amplitude_rad: 0.2_f64.to_radians(),
                frequency_hz: 12.0,
                starts_at_s: 1.5,
            },
        )
        .with_motion(
            DeviceAxis::Y,
            MotionTerm::Shake {
                amplitude_rad: 0.2_f64.to_radians(),
                frequency_hz: 11.0,
                starts_at_s: 1.5,
            },
        );
    if with_gravity {
        scenario = scenario.with_tilt(Tilt::Sway {
            amplitude_deg: 10.0,
            frequency_hz: 0.25,
        });
    }
    scenario
}

fn record(label: &'static str, mode: StabilizationMode, behavior: HorizonBehavior) -> Option<StabOutcome> {
    let mut plan = RunPlan::new(
        label,
        scenario(behavior != HorizonBehavior::Disabled),
        options(mode, behavior),
    );
    plan.pre_roll_frames = PRE_ROLL_FRAMES;
    plan.recorded_frames = RECORDED_FRAMES;
    plan.journal_start = JournalStart::AtRecordingStart {
        prehistory_ms: PREHISTORY_MS,
    };
    run(plan)
}

fn exact_request() -> ReplayRequest {
    ReplayRequest {
        tolerances: Tolerances::EXACT,
        ..ReplayRequest::verify_default()
    }
}

fn replay(text: &str, request: &ReplayRequest) -> (stab_replay::journal_log::JournalLog, ReplayReport) {
    let log = parse_journal(text).expect("журнал читается повтором");
    let report = replay_journal(&log, request).expect("повтор выполнен").report;
    (log, report)
}

/// Общая проверка режима: журнал с середины, память настоящая, повтор совпал на всех кадрах после прогрева, а без
/// восстановления памяти — нет.
fn assert_replays_exactly_and_only_with_memory(outcome: &StabOutcome, expects_vertical: bool) {
    assert_eq!(outcome.file.records_lost, 0, "очередь журнала не переполнилась");
    let (log, report) = replay(&outcome.text, &exact_request());
    assert_eq!(report.instances.len(), 1, "в журнале один экземпляр");
    let instance = &report.instances[0];
    let recorded = &log.instances[&instance.instance];

    // Журнал начался посреди жизни стабилизатора: первый кадр с прошлым кадром, предыстория обрезана.
    assert_eq!(instance.start, StartKind::MidRun, "{instance:#?}");
    let first_input = &recorded.inputs[0].record;
    assert!(
        first_input.frame_id > 60,
        "журнал должен начинаться ПОЗЖЕ создания стабилизатора, первый кадр {}",
        first_input.frame_id
    );

    // Память к началу журнала настоящая: ограничитель держит смещение после упора до записи, у Horizon вертикаль известна.
    let memory = StabilizerLongMemory::from_words(first_input.memory.v, first_input.memory.w.as_slice())
        .expect("слова памяти читаются");
    let held = memory.limiter.swing_offset_rad;
    assert!(
        held[0].hypot(held[1]) > MIN_HELD_OFFSET_RAD,
        "к началу журнала нет смещения ограничителя после упора: {held:?}"
    );
    if expects_vertical {
        assert!(
            memory.horizon.world_up_in_device.is_some(),
            "вертикаль известна к началу журнала"
        );
    }

    // На записанных кадрах упор держится (смещение ограничителя входит в поправку): совпадение не тривиально.
    let clamped_frames = recorded.frames.iter().filter(|frame| frame.clamped).count();
    assert!(clamped_frames > 100, "упор на записанных кадрах: {clamped_frames}");

    // Повтор совпал на каждом сравнимом кадре.
    assert_eq!(instance.verdict, Verdict::Match, "{instance:#?}");
    assert_eq!(report.exit_code, 0);
    assert!(
        instance.frames.compared >= 100,
        "сравнено кадров: {} (записано {})",
        instance.frames.compared,
        instance.frames.recorded
    );
    assert_eq!(instance.frames.matched, instance.frames.compared);
    assert_eq!(instance.frames.mismatched, 0);
    assert!(
        instance.worst.iter().all(|worst| worst.max_diff == 0.0),
        "бит в бит: {:?}",
        instance.worst
    );
    assert!(instance.counts.memory_restores > 0, "прогрев шёл на памяти телефона");
    eprintln!(
        "T7: режим {:?}, первый кадр журнала {}, записано {}, сравнено {}, совпало {}, возвратов памяти {}, смещение ограничителя к старту {:.4} рад",
        instance.mode,
        first_input.frame_id,
        instance.frames.recorded,
        instance.frames.compared,
        instance.frames.matched,
        instance.counts.memory_restores,
        held[0].hypot(held[1])
    );

    // Контроль: без восстановления памяти расходится заметно, на сравнимых кадрах.
    let without_memory = ReplayRequest {
        policy: ReplayPolicy {
            memory: MemoryRestore::Disabled,
            ..ReplayPolicy::default()
        },
        ..exact_request()
    };
    let (_, diverged) = replay(&outcome.text, &without_memory);
    assert_eq!(
        diverged.instances[0].verdict,
        Verdict::Mismatch,
        "{:#?}",
        diverged.instances[0]
    );
    assert_eq!(diverged.exit_code, 1);
    assert!(
        diverged.instances[0].frames.mismatched > 50,
        "{:?}",
        diverged.instances[0].frames
    );
}

#[test]
fn a_standard_mode_journal_cut_mid_life_replays_bit_for_bit_with_the_recorded_memory() {
    let Some(outcome) = record(
        "stab-replay-standard",
        StabilizationMode::Standard,
        HorizonBehavior::Disabled,
    ) else {
        return;
    };
    assert_replays_exactly_and_only_with_memory(&outcome, false);
}

#[test]
fn an_action_mode_journal_cut_mid_life_replays_bit_for_bit_with_the_recorded_memory() {
    let Some(outcome) = record(
        "stab-replay-action",
        StabilizationMode::Action,
        HorizonBehavior::Disabled,
    ) else {
        return;
    };
    assert_replays_exactly_and_only_with_memory(&outcome, false);
}

#[test]
fn a_horizon_mode_journal_with_gravity_cut_mid_life_replays_bit_for_bit_with_the_recorded_memory() {
    let Some(outcome) = record(
        "stab-replay-horizon",
        StabilizationMode::Horizon,
        HorizonBehavior::Full360Lock,
    ) else {
        return;
    };
    assert_replays_exactly_and_only_with_memory(&outcome, true);
    // Горизонт реально участвовал: на записанных кадрах применённый крен заметен.
    let stab = motion_rig::StabRecords::of(&outcome.file);
    let tilted = stab
        .frames(stab.recording_instance())
        .iter()
        .filter(|frame| {
            frame["horizon"]["applied_roll_rad"]
                .as_f64()
                .is_some_and(|roll| roll.abs() > 0.01)
        })
        .count();
    assert!(tilted > 100, "горизонт работал на кадрах записи: {tilted}");
}
