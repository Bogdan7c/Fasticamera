//! Повтор целого журнала: выбор экземпляров, настройки, повтор, сверка, общий итог.

use serde_json::Value;

use crate::engine::replay_instance;
use crate::error::ReplayError;
use crate::frame_rows::FrameRow;
use crate::journal_log::JournalLog;
use crate::policy::{ReplayMode, ReplayPolicy};
use crate::replay_config::load_config;
use crate::report::{JournalSummary, PolicySummary, REPORT_SCHEMA, ReplayReport};
use crate::tolerances::Tolerances;
use crate::verdict::Verdict;
use crate::verify::{VerifyOptions, verify_instance};

/// Что просили повторить.
#[derive(Debug, Clone)]
pub struct ReplayRequest {
    /// Только этот экземпляр (`None` — все).
    pub instance: Option<u32>,
    /// Допуски сравнения.
    pub tolerances: Tolerances,
    /// Правила повтора.
    pub policy: ReplayPolicy,
    /// Изменения настроек поверх журнала (режим настройки).
    pub spec_override: Option<Value>,
}

impl ReplayRequest {
    /// Проверка по умолчанию: допуски телефон ↔ ПК, штатный прогрев.
    pub fn verify_default() -> Self {
        Self {
            instance: None,
            tolerances: Tolerances::PHONE_VS_PC,
            policy: ReplayPolicy::default(),
            spec_override: None,
        }
    }
}

/// Отчёт и ряды `--frames-out`.
pub struct ReplayOutcome {
    pub report: ReplayReport,
    pub rows: Vec<FrameRow>,
}

/// Повторяет экземпляры журнала и сверяет их с записанным.
pub fn replay_journal(log: &JournalLog, request: &ReplayRequest) -> Result<ReplayOutcome, ReplayError> {
    if log.instances.is_empty() && log.configs.is_empty() {
        return Err(ReplayError::NoStabilizationLayer);
    }
    let mode = if request.spec_override.is_some() {
        ReplayMode::Tune
    } else {
        ReplayMode::Verify
    };
    let selected: Vec<u32> = match request.instance {
        Some(requested) if !log.instances.contains_key(&requested) => {
            return Err(ReplayError::UnknownInstance {
                requested,
                available: log.instances.keys().copied().collect(),
            });
        }
        Some(requested) => vec![requested],
        None => log.instances.keys().copied().collect(),
    };

    let mut instances = Vec::new();
    let mut rows = Vec::new();
    let mut hole_threshold_ns = None;
    for instance in selected {
        let instance_log = &log.instances[&instance];
        let record = log.config_of(instance).ok_or(ReplayError::MissingConfig { instance })?;
        let config = load_config(record, request.spec_override.as_ref())?;
        hole_threshold_ns.get_or_insert(i64::try_from(config.config.max_gyro_gap().as_nanos()).unwrap_or(i64::MAX));
        let replay = replay_instance(instance_log, &log.gyro, &config, &request.policy)?;
        let outcome = verify_instance(
            log,
            instance_log,
            &config,
            &replay,
            &VerifyOptions {
                tolerances: &request.tolerances,
                mode,
            },
        );
        instances.push(outcome.report);
        rows.extend(outcome.rows);
    }

    let verdict = instances
        .iter()
        .map(|instance| instance.verdict)
        .reduce(Verdict::worst)
        .unwrap_or(Verdict::NothingToCompare);
    let header = log.header.clone().unwrap_or_default();
    let report = ReplayReport {
        schema: REPORT_SCHEMA,
        mode,
        verdict,
        exit_code: verdict.exit_code(),
        tolerances: request.tolerances,
        policy: PolicySummary {
            warm_up_past_ns: request.policy.warm_up_past_ns,
            memory: request.policy.memory,
        },
        journal: JournalSummary {
            footer_present: log.footer_present,
            truncated_tail: log.truncated_tail,
            schema: header.schema,
            layers: header.layers,
            stab_full_grid: header.stab_full_grid,
            skipped_lines: log.skipped_lines,
            gyro_samples: log.gyro.len(),
            gyro_holes: hole_threshold_ns.map_or(0, |threshold| log.gyro.holes_wider_than(threshold).len()),
            lane_losses: log.lane_losses.clone(),
        },
        instances,
    };
    Ok(ReplayOutcome { report, rows })
}
