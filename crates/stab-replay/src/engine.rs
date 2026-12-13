//! Повтор одного экземпляра стабилизатора: те же вызовы в том же порядке, что были на телефоне.
//!
//! Порядок на каждый кадр журнала (он доказан эталонным тестом стабилизатора `long_memory_replay.rs`):
//! 1. управляющие вызовы с `before_frame_id` этого кадра (ориентация, сброс, `flush`);
//! 2. сырые отсчёты гироскопа до `gyro_hwm_ns` («высокая вода» кадра), ещё не поданные, каждый ровно один раз;
//! 3. `set_active_source_rect`, затем `push_frame` с гравитацией ровно как на телефоне;
//! 4. в прогреве — СРАЗУ после вызова `restore_long_memory` из слов `stab_input.memory`. Отложить до следующего
//!    кадра нельзя: восстановление затёрло бы `reset` или смену ориентации, случившиеся между кадрами.
//!
//! Подачи с `ingest != pushed` в стабилизатор на телефоне не шли, повтор их только считает.

use std::collections::BTreeMap;

use frame_journal::record::{
    StabControlOp, StabControlRecord, StabFrameRecord, StabIngest, StabInputRecord, StabOrientation, StabPushReport,
};
use serde::Serialize;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample as ShellGyroSample};
use video_stabilization::{StabilizerLongMemory, StabilizerOutput, VideoOrientationHint, VideoStabilizer};

use crate::error::ReplayError;
use crate::frame_input::{InputBuildError, build_frame_input};
use crate::gyro_pool::{GyroCursor, GyroPool};
use crate::journal_log::{InputEntry, InstanceLog};
use crate::policy::{MemoryRestore, ReplayPolicy};
use crate::record_mapping::{FrameKey, frame_record, grid_values, push_report_record};
use crate::replay_config::ReplayConfig;

/// С чего начался повтор экземпляра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartKind {
    /// Журнал содержит самое начало жизни стабилизатора (у первого кадра нет прошлого кадра): память пуста и
    /// у повтора, и у телефона, прогрев не нужен.
    InstanceStart,
    /// Журнал начался посреди съёмки (предыстория): прогрев по долгой памяти из журнала.
    MidRun,
}

/// Выходной кадр повтора.
#[derive(Debug, Clone)]
pub struct ReplayedFrame {
    /// Запись `stab_frame`, какой её написал бы телефон.
    pub record: StabFrameRecord,
    /// Сетка кадра, плоский ряд `u0, v0, u1, v1, ...`; только если журнал хранит сетку этого кадра.
    pub grid: Option<Vec<f32>>,
    /// Время сенсора ВХОДНОГО кадра с тем же `frame_id` (по нему решается, закончился ли прогрев).
    pub input_sensor_ns: i64,
}

/// Отчёт о подаче кадра: что записал телефон и что получилось у повтора.
#[derive(Debug, Clone)]
pub struct PushObservation {
    /// Номер кадра.
    pub frame_id: u64,
    /// Порядковый номер кадра.
    pub seq: u64,
    /// Время сенсора, нс.
    pub sensor_ns: i64,
    /// Запись телефона.
    pub recorded: frame_journal::record::StabPushReport,
    /// Отчёт повтора.
    pub replayed: frame_journal::record::StabPushReport,
    /// Окно кадра целиком лежит в части гироскопа, которую хранит журнал. В начале журнала окно может
    /// заходить в историю до его первого отсчёта: телефон её видел, журнал уже нет, и расхождение отчётов там
    /// — граница журнала, а не дефект записи.
    pub gyro_history_complete: bool,
}

/// Счётчики вызовов повтора.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct ReplayCounts {
    /// Записей `stab_input` экземпляра.
    pub inputs: usize,
    /// Подано в стабилизатор (`ingest = pushed`).
    pub pushed: usize,
    /// Подач без геометрии (`no_geometry`): в стабилизатор не шли.
    pub no_geometry: usize,
    /// Подач с негодным временем (`bad_timing`): в стабилизатор не шли.
    pub bad_timing: usize,
    /// Применено ориентаций и сбросов.
    pub controls_applied: usize,
    /// Вызовов `flush`.
    pub flushes: usize,
    /// Отметки `ring_swapped` (только счёт).
    pub ring_swapped: usize,
    /// Отметки `dropped` (только счёт).
    pub dropped: usize,
    /// Сколько раз после вызова восстановлена долгая память.
    pub memory_restores: usize,
    /// Сколько отсчётов гироскопа отдано стабилизатору.
    pub gyro_samples_fed: usize,
}

/// Результат повтора экземпляра.
#[derive(Debug, Clone)]
pub struct InstanceReplay {
    /// С чего начался повтор.
    pub start: StartKind,
    /// Первый кадр, поданный в стабилизатор: `(frame_id, seq, sensor_ns)`.
    pub first_pushed: (u64, u64, i64),
    /// Выходные кадры повтора в порядке выдачи.
    pub frames: Vec<ReplayedFrame>,
    /// Сравнение отчётов о подаче: по одному на подачу, где оно осмысленно.
    pub pushes: Vec<PushObservation>,
    /// Выходные кадры с этим временем сенсора входа и позже считаются сравнимыми.
    pub comparable_from_ns: i64,
    /// Счётчики.
    pub counts: ReplayCounts,
}

fn orientation_hint(orientation: StabOrientation) -> VideoOrientationHint {
    match orientation {
        StabOrientation::Landscape0 => VideoOrientationHint::Landscape0,
        StabOrientation::Portrait90 => VideoOrientationHint::Portrait90,
        StabOrientation::ReverseLandscape180 => VideoOrientationHint::ReverseLandscape180,
        StabOrientation::ReversePortrait270 => VideoOrientationHint::ReversePortrait270,
    }
}

fn op_name(op: StabControlOp) -> &'static str {
    match op {
        StabControlOp::OrientationLive => "orientation_live",
        StabControlOp::OrientationFreeze => "orientation_freeze",
        StabControlOp::OrientationRelease => "orientation_release",
        StabControlOp::Reset => "reset",
        StabControlOp::Flush => "flush",
        StabControlOp::RingSwapped => "ring_swapped",
        StabControlOp::Dropped => "dropped",
    }
}

/// Состояние одного прогона: стабилизатор, курсор гироскопа и накопленные выходы.
struct Run<'a> {
    log: &'a InstanceLog,
    config: &'a ReplayConfig,
    gyro: &'a GyroPool,
    cursor: GyroCursor,
    stabilizer: VideoStabilizer,
    counts: ReplayCounts,
    /// `(seq, sensor_ns)` входов по `frame_id`: ключ выходного кадра берётся оттуда.
    input_keys: BTreeMap<u64, (u64, i64)>,
    outputs: Vec<StabilizerOutput>,
}

impl Run<'_> {
    fn apply_control(&mut self, control: &StabControlRecord) -> Result<(), ReplayError> {
        let hint = |orientation: Option<StabOrientation>| {
            orientation
                .map(orientation_hint)
                .ok_or(ReplayError::ControlWithoutOrientation {
                    instance: control.instance,
                    before_frame_id: control.before_frame_id,
                    op: op_name(control.op),
                })
        };
        match control.op {
            StabControlOp::OrientationLive => {
                self.stabilizer.set_live_orientation(hint(control.orientation)?);
                self.counts.controls_applied += 1;
            }
            StabControlOp::OrientationFreeze => {
                self.stabilizer
                    .freeze_orientation_for_recording(hint(control.orientation)?);
                self.counts.controls_applied += 1;
            }
            StabControlOp::OrientationRelease => {
                self.stabilizer.release_orientation_after_recording();
                self.counts.controls_applied += 1;
            }
            StabControlOp::Reset => {
                self.stabilizer.reset();
                self.counts.controls_applied += 1;
            }
            StabControlOp::Flush => {
                self.outputs.extend(self.stabilizer.flush());
                self.counts.flushes += 1;
            }
            StabControlOp::RingSwapped => self.counts.ring_swapped += 1,
            StabControlOp::Dropped => self.counts.dropped += 1,
        }
        Ok(())
    }

    /// Отдаёт стабилизатору отсчёты гироскопа до «высокой воды» кадра.
    fn feed_gyro(&mut self, high_water_ns: i64) {
        let batch: Vec<ShellGyroSample> = self
            .gyro
            .take_until(&mut self.cursor, high_water_ns)
            .iter()
            .map(|sample| ShellGyroSample {
                time: BoottimeNanos::from_nanos(sample.t_ns),
                velocity: AngularVelocity {
                    x_rad_per_s: sample.x,
                    y_rad_per_s: sample.y,
                    z_rad_per_s: sample.z,
                },
            })
            .collect();
        self.counts.gyro_samples_fed += batch.len();
        self.stabilizer.ingest_gyro_samples(&batch);
    }

    /// Возвращает стабилизатору долгую память телефона после этого вызова.
    fn restore_memory(&mut self, entry: &InputEntry) -> Result<(), ReplayError> {
        let memory = &entry.record.memory;
        let restored = StabilizerLongMemory::from_words(memory.v, memory.w.as_slice()).map_err(|error| {
            ReplayError::BadMemory {
                instance: self.config.instance,
                frame_id: entry.record.frame_id,
                message: error.to_string(),
            }
        })?;
        self.stabilizer.restore_long_memory(&restored);
        self.counts.memory_restores += 1;
        Ok(())
    }
}

/// Отчёт о подаче записанного кадра: у принятого кадра он обязан быть (у отвергнутых его нет и повтор их не гонит).
fn pushed_report_of(record: &StabInputRecord, instance: u32) -> Result<StabPushReport, ReplayError> {
    record.push.ok_or(ReplayError::BadInput {
        instance,
        frame_id: record.frame_id,
        source: InputBuildError::MissingPushReport,
    })
}

/// Повторяет экземпляр по журналу.
///
/// `policy.memory = Disabled` — отладочный шов: повтор с середины без восстановления памяти.
pub fn replay_instance(
    log: &InstanceLog,
    gyro: &GyroPool,
    config: &ReplayConfig,
    policy: &ReplayPolicy,
) -> Result<InstanceReplay, ReplayError> {
    let instance = config.instance;
    let first_entry = log
        .inputs
        .iter()
        .find(|entry| entry.record.ingest == StabIngest::Pushed)
        .ok_or(ReplayError::NoPushedFrames { instance })?;
    let first = &first_entry.record;
    let first_push = pushed_report_of(first, instance)?;
    // Первый кадр без «прошлого кадра» (шаг времени 0): журнал держит начало жизни стабилизатора.
    let start = if first_push.step_dt_ns == 0 {
        StartKind::InstanceStart
    } else {
        StartKind::MidRun
    };
    let (comparable_from_ns, restore_until_ns) = match start {
        StartKind::InstanceStart => (i64::MIN, None),
        StartKind::MidRun => {
            let warm_up_end = first.sensor_ns.saturating_add(policy.warm_up_past_ns);
            // Память возвращается ещё и на глубину look-ahead: пока очередь не набралась, выходы неполны.
            (warm_up_end, Some(warm_up_end.saturating_add(config.latency_budget_ns)))
        }
    };

    let mut run = Run {
        log,
        config,
        gyro,
        cursor: GyroCursor::default(),
        stabilizer: VideoStabilizer::new(config.config),
        counts: ReplayCounts {
            inputs: log.inputs.len(),
            ..ReplayCounts::default()
        },
        input_keys: log
            .inputs
            .iter()
            .map(|entry| (entry.record.frame_id, (entry.record.seq, entry.record.sensor_ns)))
            .collect(),
        outputs: Vec::new(),
    };
    let mut pushes = Vec::new();
    let mut frames = Vec::new();
    let mut pushed_calls = 0usize;

    for entry in &log.inputs {
        for control in &entry.controls_before {
            run.apply_control(control)?;
        }
        let record = &entry.record;
        if let Some(high_water_ns) = record.gyro_hwm_ns {
            run.feed_gyro(high_water_ns);
        }
        match record.ingest {
            StabIngest::Pushed => {}
            StabIngest::NoGeometry => {
                run.counts.no_geometry += 1;
                continue;
            }
            StabIngest::BadTiming => {
                run.counts.bad_timing += 1;
                continue;
            }
        }
        let input = build_frame_input(record).map_err(|source| ReplayError::BadInput {
            instance,
            frame_id: record.frame_id,
            source,
        })?;
        run.stabilizer.set_active_source_rect(input.source_rect);
        let output = run.stabilizer.push_frame(input.frame, input.gravity);
        pushed_calls += 1;
        run.counts.pushed += 1;
        run.outputs.push(output);

        // У первого кадра повтора с середины нет «прошлого кадра», его отчёт заведомо отличается от записи.
        let report_is_comparable = pushed_calls > 1 || start == StartKind::InstanceStart;
        let recorded_push = pushed_report_of(record, instance)?;
        let max_gap_ns = i64::try_from(config.config.max_gyro_gap().as_nanos()).unwrap_or(i64::MAX);
        let gyro_history_complete = gyro
            .first_ns()
            .is_some_and(|first| recorded_push.window_from_ns.saturating_sub(max_gap_ns) >= first);
        if report_is_comparable && let Some(report) = run.stabilizer.last_push_report() {
            pushes.push(PushObservation {
                frame_id: record.frame_id,
                seq: record.seq,
                sensor_ns: record.sensor_ns,
                recorded: recorded_push,
                replayed: push_report_record(&report),
                gyro_history_complete,
            });
        }
        if policy.memory == MemoryRestore::FromJournal
            && restore_until_ns.is_some_and(|until| record.sensor_ns <= until)
        {
            run.restore_memory(entry)?;
        }
        drain_outputs(&mut run, &mut frames);
    }
    for control in &log.trailing_controls {
        run.apply_control(control)?;
    }
    drain_outputs(&mut run, &mut frames);

    Ok(InstanceReplay {
        start,
        first_pushed: (first.frame_id, first.seq, first.sensor_ns),
        frames,
        pushes,
        comparable_from_ns,
        counts: run.counts,
    })
}

/// Переводит накопленные выходы стабилизатора в записи кадров.
fn drain_outputs(run: &mut Run<'_>, frames: &mut Vec<ReplayedFrame>) {
    for output in std::mem::take(&mut run.outputs) {
        let Some(frame) = output.frame() else { continue };
        let frame_id = frame.frame_id;
        let (seq, input_sensor_ns) = run.input_keys.get(&frame_id).copied().unwrap_or((0, i64::MAX));
        let key = FrameKey {
            instance: run.config.instance,
            seq,
            sensor_ns: input_sensor_ns,
            mode: run.config.mode,
        };
        let Some(record) = frame_record(key, &output) else {
            continue;
        };
        let grid = run
            .log
            .grids
            .contains_key(&frame_id)
            .then(|| grid_values(&output))
            .flatten();
        frames.push(ReplayedFrame {
            record,
            grid,
            input_sensor_ns,
        });
    }
}
