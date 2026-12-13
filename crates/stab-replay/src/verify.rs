//! Сверка повтора экземпляра с журналом и сборка отчёта.
//!
//! Три источника «вход неполон» (любой даёт код выхода 2, см. [`crate::verdict`]):
//! 1. потеря записей полосы `stabilization` (событие журнала);
//! 2. отсчёты гироскопа повтора в окне кадра не те, что видел телефон (число, первый и последний отсчёт,
//!    покрытие): так видна и выброшенная пачка `gyro_samples`, и дыра, которую телефон считал покрытой;
//! 3. кадр без записи на одной из сторон: `stab_frame` без `stab_input` или выход повтора внутри журнала без
//!    `stab_frame`. Хвост (выходы позже последней записи `stab_frame`) и начало (записи кадров до первой
//!    подачи) нормальны: запись отстаёт от подачи на глубину look-ahead.

use std::collections::{BTreeMap, BTreeSet};

use frame_journal::record::{StabFrameRecord, StabInputRecord};

use crate::compare::{FrameComparison, Quantity, compare_frame, compare_push};
use crate::engine::{InstanceReplay, ReplayedFrame};
use crate::frame_rows::FrameRow;
use crate::journal_log::{InstanceLog, JournalLog};
use crate::policy::ReplayMode;
use crate::replay_config::ReplayConfig;
use crate::report::{FrameCounts, FrameRef, HoleFinding, InputGaps, InstanceReport, PushSummary, WorstQuantity};
use crate::tolerances::Tolerances;
use crate::verdict::Verdict;

/// Сколько худших кадров попадает в отчёт.
const WORST_FRAMES: usize = 10;

/// Что нужно сверке сверх самого повтора.
pub struct VerifyOptions<'a> {
    /// Допуски.
    pub tolerances: &'a Tolerances,
    /// Проверка или настройка.
    pub mode: ReplayMode,
}

/// Результат сверки: отчёт и ряды для `--frames-out`.
pub struct InstanceOutcome {
    pub report: InstanceReport,
    pub rows: Vec<FrameRow>,
}

/// Строгость кадра для сортировки худших: признак исхода — самое тяжёлое, дальше отношение разности к допуску.
fn severity(comparison: &FrameComparison, tolerances: &Tolerances) -> f64 {
    if !comparison.flags.is_empty() {
        return f64::MAX;
    }
    comparison
        .diffs
        .quantities()
        .into_iter()
        .map(|(quantity, diff)| {
            let tolerance = quantity.tolerance(tolerances);
            if tolerance > 0.0 {
                diff / tolerance
            } else if diff > 0.0 {
                f64::MAX / 2.0
            } else {
                0.0
            }
        })
        .fold(0.0, f64::max)
}

/// Накопитель наибольших разностей по величинам.
#[derive(Default)]
struct WorstTracker {
    by_quantity: BTreeMap<Quantity, WorstQuantity>,
}

impl WorstTracker {
    fn observe(&mut self, comparison: &FrameComparison, tolerances: &Tolerances) {
        for (quantity, diff) in comparison.diffs.quantities() {
            let tolerance = quantity.tolerance(tolerances);
            let entry = self.by_quantity.entry(quantity).or_insert(WorstQuantity {
                quantity,
                tolerance,
                max_diff: 0.0,
                frame_id: comparison.frame_id,
                exceeded_frames: 0,
            });
            // Бесконечная разность («значение есть против нет») больше любого числа и тоже становится наибольшей.
            if diff > entry.max_diff {
                entry.max_diff = diff;
                entry.frame_id = comparison.frame_id;
            }
            if diff > tolerance {
                entry.exceeded_frames += 1;
            }
        }
    }
}

/// Дыры гироскопа внутри окон кадров, о которых телефон не сообщал.
fn find_unexplained_holes(journal: &JournalLog, log: &InstanceLog, config: &ReplayConfig, gaps: &mut InputGaps) {
    let max_gap_ns = i64::try_from(config.config.max_gyro_gap().as_nanos()).unwrap_or(i64::MAX);
    for hole in journal.gyro.holes_wider_than(max_gap_ns) {
        // Телефон видел эту дыру сам (деградация `gap`): она в журнале как событие кадра, а не как дефект записи.
        let first_unseen = log
            .inputs
            .iter()
            // У кадров, не дошедших до стабилизатора (`no_geometry`, `bad_timing`), отчёта о подаче нет: окна нет.
            .filter_map(|entry| entry.record.push.as_ref().map(|push| (entry, push)))
            .filter(|(_, push)| push.window_from_ns < hole.to_ns && push.window_to_ns > hole.from_ns)
            .find(|(_, push)| match (push.gap_from_ns, push.gap_to_ns) {
                (Some(from), Some(to)) => !(from < hole.to_ns && to > hole.from_ns),
                _ => true,
            })
            .map(|(entry, _)| entry.record.frame_id);
        if let Some(first_frame_id) = first_unseen {
            gaps.unexplained_gyro_holes.push(HoleFinding { hole, first_frame_id });
        }
    }
}

/// Сверяет повтор экземпляра с журналом.
pub fn verify_instance(
    journal: &JournalLog,
    log: &InstanceLog,
    config: &ReplayConfig,
    replay: &InstanceReplay,
    options: &VerifyOptions<'_>,
) -> InstanceOutcome {
    let tolerances = options.tolerances;
    // Обратный порядок при сборе в карту оставляет ПЕРВУЮ запись с таким `frame_id`.
    let recorded: BTreeMap<u64, &StabFrameRecord> =
        log.frames.iter().rev().map(|frame| (frame.frame_id, frame)).collect();
    let inputs: BTreeMap<u64, &StabInputRecord> = log
        .inputs
        .iter()
        .rev()
        .map(|entry| (entry.record.frame_id, &entry.record))
        .collect();
    let first_input_id = log.inputs.iter().map(|entry| entry.record.frame_id).min().unwrap_or(0);
    let last_recorded_id = log.frames.iter().map(|frame| frame.frame_id).max();

    let mut counts = FrameCounts {
        recorded: log.frames.len(),
        replayed: replay.frames.len(),
        ..FrameCounts::default()
    };
    let mut gaps = InputGaps {
        lane_lost_records: journal.lane_losses.iter().map(|loss| loss.count).sum(),
        ..InputGaps::default()
    };
    let mut worst = WorstTracker::default();
    let mut compared_frames: Vec<FrameComparison> = Vec::new();
    let mut rows = Vec::with_capacity(replay.frames.len());
    let mut first_comparable = None;
    let mut replayed_ids = BTreeSet::new();

    for frame in &replay.frames {
        let frame_id = frame.record.frame_id;
        replayed_ids.insert(frame_id);
        let comparable = frame.input_sensor_ns >= replay.comparable_from_ns;
        let journal_record = recorded.get(&frame_id).copied();
        let comparison = journal_record.filter(|_| comparable).map(|journal_frame| {
            let valid_area = inputs.get(&frame_id).map_or([0; 4], |input| input.valid_area);
            compare_frame(journal_frame, frame, log.grids.get(&frame_id), valid_area, tolerances)
        });
        if comparable && journal_record.is_none() {
            if last_recorded_id.is_none_or(|last| frame_id > last) {
                counts.unrecorded_tail += 1;
            } else {
                counts.missing_in_journal += 1;
                gaps.frames_missing_in_journal.push(frame_id);
            }
        }
        if let Some(comparison) = &comparison {
            counts.compared += 1;
            if comparison.matches() {
                counts.matched += 1;
            } else {
                counts.mismatched += 1;
            }
            worst.observe(comparison, tolerances);
            first_comparable.get_or_insert(FrameRef {
                frame_id: comparison.frame_id,
                seq: comparison.seq,
                sensor_ns: comparison.sensor_ns,
            });
            compared_frames.push(comparison.clone());
        }
        rows.push(row_of(
            config.instance,
            frame,
            journal_record,
            comparable,
            comparison.as_ref(),
        ));
    }

    // Записи телефона без входа и без выхода повтора.
    for frame in &log.frames {
        match inputs.get(&frame.frame_id) {
            None if frame.frame_id >= first_input_id => {
                counts.without_input += 1;
                gaps.frames_without_input.push(frame.frame_id);
            }
            Some(input) if input.sensor_ns >= replay.comparable_from_ns && !replayed_ids.contains(&frame.frame_id) => {
                counts.missing_in_replay += 1;
            }
            _ => {}
        }
    }

    // Отчёты о подаче: входы сходятся до выходов, поэтому видят испорченный отсчёт на его кадре.
    let mut push = PushSummary::default();
    for observation in &replay.pushes {
        if !observation.gyro_history_complete {
            push.skipped_without_gyro_history += 1;
            continue;
        }
        let comparison = compare_push(observation, tolerances);
        push.compared += 1;
        if comparison.gyro_input_differs() {
            push.gyro_input_differs = true;
            gaps.gyro_window_differs.push(comparison.frame_id);
        }
        if !comparison.matches() {
            push.mismatched += 1;
            if push.first_mismatch.is_none() {
                push.first_mismatch = Some(comparison.clone());
            }
            push.mismatches.push(comparison);
        }
    }
    find_unexplained_holes(journal, log, config, &mut gaps);

    compared_frames.sort_by(|left, right| severity(right, tolerances).total_cmp(&severity(left, tolerances)));
    compared_frames.truncate(WORST_FRAMES);

    let verdict = decide(options.mode, &counts, &push, &gaps);
    let first_config = journal.config_of(config.instance);
    let report = InstanceReport {
        instance: config.instance,
        mode: config.mode,
        algorithm_version: first_config.map_or(0, |record| record.algorithm_version),
        start: replay.start,
        config_overridden: config.overridden,
        config_changed_during_life: first_config.is_some_and(|first| {
            journal
                .configs_of(config.instance)
                .any(|other| other.spec != first.spec)
        }),
        first_pushed: FrameRef {
            frame_id: replay.first_pushed.0,
            seq: replay.first_pushed.1,
            sensor_ns: replay.first_pushed.2,
        },
        first_comparable,
        counts: replay.counts,
        frames: counts,
        worst: worst.by_quantity.into_values().collect(),
        worst_frames: compared_frames,
        push,
        input_gaps: gaps,
        verdict,
    };
    InstanceOutcome { report, rows }
}

/// Итог экземпляра по счётчикам (правила — в [`crate::verdict`]).
fn decide(mode: ReplayMode, counts: &FrameCounts, push: &PushSummary, gaps: &InputGaps) -> Verdict {
    if mode == ReplayMode::Tune {
        return Verdict::Tuned;
    }
    if counts.compared == 0 {
        return Verdict::NothingToCompare;
    }
    if gaps.any() {
        return Verdict::InputIncomplete;
    }
    if counts.mismatched == 0 && counts.missing_in_replay == 0 && push.mismatched == 0 {
        Verdict::Match
    } else {
        Verdict::Mismatch
    }
}

/// Ряд `--frames-out`.
fn row_of(
    instance: u32,
    frame: &ReplayedFrame,
    journal: Option<&StabFrameRecord>,
    comparable: bool,
    comparison: Option<&FrameComparison>,
) -> FrameRow {
    FrameRow {
        instance,
        frame_id: frame.record.frame_id,
        seq: frame.record.seq,
        sensor_ns: frame.record.sensor_ns,
        comparable,
        journal: journal.copied(),
        replay: frame.record,
        diffs: comparison.map(|comparison| comparison.diffs),
    }
}
