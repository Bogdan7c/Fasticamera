//! Общие заготовки сквозных тестов повтора: кэш записанных съёмок, построение журнала, запуск повтора.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, reason = "общий тестовый стенд")]

use std::sync::OnceLock;

use super::motion::{FRAME_DT_NS, Shot, handheld_with_flicks, main_camera_geometry};
use super::recorder::{Recording, Scenario, record};
use super::tamper::{edit_first, join};
use serde_json::json;
use shell_contract::motion::GyroSample;
use stab_replay::error::ReplayError;
use stab_replay::journal_reader::parse_journal;
use stab_replay::policy::DEFAULT_WARM_UP_PAST_NS;
use stab_replay::report::ReplayReport;
use stab_replay::run::{ReplayOutcome, ReplayRequest, replay_journal};
use stab_replay::tolerances::Tolerances;

/// Кадр, с которого начинается журнал «с середины съёмки».
pub const MID_RUN_START: u64 = 300;

pub fn gyro() -> &'static [GyroSample] {
    static GYRO: OnceLock<Vec<GyroSample>> = OnceLock::new();
    GYRO.get_or_init(handheld_with_flicks)
}

pub fn shot_of(scenario: &Scenario) -> Shot<'static> {
    Shot {
        gyro: gyro(),
        geometry: main_camera_geometry(),
        initial_up_in_device: scenario.initial_up_in_device,
    }
}

pub fn recording_of(scenario: Scenario) -> Recording {
    let shot = shot_of(&scenario);
    record(scenario, &shot)
}

pub fn action_recording() -> &'static Recording {
    static RECORDING: OnceLock<Recording> = OnceLock::new();
    RECORDING.get_or_init(|| recording_of(Scenario::action()))
}

pub fn standard_recording() -> &'static Recording {
    static RECORDING: OnceLock<Recording> = OnceLock::new();
    RECORDING.get_or_init(|| recording_of(Scenario::standard()))
}

pub fn horizon_recording() -> &'static Recording {
    static RECORDING: OnceLock<Recording> = OnceLock::new();
    RECORDING.get_or_init(|| recording_of(Scenario::horizon()))
}

pub fn exact_request() -> ReplayRequest {
    ReplayRequest {
        tolerances: Tolerances::EXACT,
        ..ReplayRequest::verify_default()
    }
}

/// Строки журнала, закрытого штатно (с итоговой строкой).
pub fn closed_journal(recording: &Recording, first_call: u64) -> Vec<String> {
    let mut lines = recording.journal_lines(first_call);
    lines.push(Recording::footer_line());
    lines
}

pub fn replay_lines(lines: &[String], request: &ReplayRequest) -> Result<ReplayOutcome, ReplayError> {
    let log = parse_journal(&join(lines)).expect("журнал читается");
    replay_journal(&log, request)
}

pub fn report_of(lines: &[String], request: &ReplayRequest) -> ReplayReport {
    replay_lines(lines, request).expect("журнал пригоден").report
}

/// Сколько кадров сравнимо при прогреве по умолчанию: выходы с входом не раньше первого кадра + прогрев.
pub fn warm_up_frames() -> u64 {
    (DEFAULT_WARM_UP_PAST_NS as u64).div_ceil(FRAME_DT_NS as u64)
}

/// Кадр, чья середина экспозиции ближе всего к `time_ns`, и ближайший отсчёт гироскопа.
pub fn nearest_gyro_sample(time_ns: f64) -> (usize, i64) {
    let (index, sample) = gyro()
        .iter()
        .enumerate()
        .min_by_key(|(_, sample)| (sample.time.as_nanos() as f64 - time_ns).abs() as i64)
        .unwrap();
    (index, sample.time.as_nanos())
}

pub trait IntoRequest {
    fn into_request(self) -> ReplayRequest;
}

impl IntoRequest for Tolerances {
    fn into_request(self) -> ReplayRequest {
        ReplayRequest {
            tolerances: self,
            ..ReplayRequest::verify_default()
        }
    }
}

/// Правит `correction[0]` записи `stab_frame` кадра 400 на `delta`.
pub fn with_shifted_correction(delta: f64) -> Vec<String> {
    let mut lines = closed_journal(action_recording(), 0);
    edit_first(
        &mut lines,
        |line| line["k"] == "stab_frame" && line["frame_id"] == 400,
        |line| {
            let value = line["correction"][0].as_f64().unwrap();
            line["correction"][0] = json!(value + delta);
        },
    );
    lines
}
