//! Телеметрия длительного прогона и экранные подсказки хлопков для сценария `video-probe` 06a.
//!
//! Вынесено из `video_probe.rs`, чтобы главный автомат пробы оставался компактным и читаемым.

use std::time::{Duration, Instant};

use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptKind};
use shell_contract::power::{BatterySample, PowerSampling};

use super::video_probe_report::{ClapPromptMark, VideoProbeMinuteSnapshot, VideoProbeObservation, probe_drops_total};
use super::viewfinder_metrics::millis;
use crate::camera_presentation::CameraPresentation;
use crate::clock_offset::{ClockOffsetSource, SystemClocks, monotonic_now};
use crate::power_measurement::ThermalSnapshot;
use crate::scenario::observing::{ScenarioContext, stage_fields};

/// Автомат подсказок оператору «ПРИГОТОВЬТЕСЬ К ХЛОПКУ → ХЛОПНИТЕ СЕЙЧАС» для ручной сверки A/V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClapPromptTracker {
    Disabled,
    Idle {
        start_done: bool,
        end_done: bool,
    },
    Showing {
        start_done: bool,
        end_done: bool,
        until: Instant,
    },
}

impl ClapPromptTracker {
    pub(super) fn new(enabled: bool) -> Self {
        if enabled {
            Self::Idle {
                start_done: false,
                end_done: false,
            }
        } else {
            Self::Disabled
        }
    }

    pub(super) fn clear_if_active(&self, context: &ScenarioContext<'_>) {
        if !matches!(self, Self::Disabled) {
            let _ = context.services.operator_prompt.clear();
        }
    }

    /// Обновляет подсказки на экране в начале (8–10 с) и перед концом (за 15 с до конца) записи.
    pub(super) fn update(
        self,
        context: &mut ScenarioContext<'_>,
        elapsed: Duration,
        duration_ms: u64,
        obs: &mut VideoProbeObservation,
    ) -> Self {
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        match self {
            Self::Disabled => Self::Disabled,
            Self::Showing {
                start_done,
                end_done,
                until,
            } if context.now >= until => {
                let _ = context.services.operator_prompt.clear();
                Self::Idle { start_done, end_done }
            }
            Self::Idle {
                start_done: false,
                end_done,
            } if (8_000..10_000).contains(&elapsed_ms) => {
                let _ = context.services.operator_prompt.show(&OperatorPrompt::new(
                    OperatorPromptKind::Prepare,
                    "ПРИГОТОВЬТЕСЬ К ХЛОПКУ",
                    "хлопок для сверки синхронизации A/V",
                ));
                Self::Showing {
                    start_done: false,
                    end_done,
                    until: context.now + Duration::from_secs(2),
                }
            }
            Self::Idle {
                start_done: false,
                end_done,
            } if elapsed_ms >= 10_000 => {
                let _ = context.services.operator_prompt.show(&OperatorPrompt::new(
                    OperatorPromptKind::Act,
                    "ХЛОПНИТЕ СЕЙЧАС",
                    "метка начала записи",
                ));
                record_clap_mark(context, obs, "clap_start", elapsed_ms);
                Self::Showing {
                    start_done: true,
                    end_done,
                    until: context.now + Duration::from_secs(2),
                }
            }
            Self::Idle {
                start_done: true,
                end_done: false,
            } if duration_ms >= 35_000 && elapsed_ms >= duration_ms - 15_000 => {
                let _ = context.services.operator_prompt.show(&OperatorPrompt::new(
                    OperatorPromptKind::Act,
                    "ХЛОПНИТЕ СЕЙЧАС",
                    "метка конца записи",
                ));
                record_clap_mark(context, obs, "clap_end", elapsed_ms);
                Self::Showing {
                    start_done: true,
                    end_done: true,
                    until: context.now + Duration::from_secs(2),
                }
            }
            other => other,
        }
    }
}

fn record_clap_mark(
    context: &mut ScenarioContext<'_>,
    obs: &mut VideoProbeObservation,
    label: &'static str,
    elapsed_ms: u64,
) {
    let boottime_ns = SystemClocks
        .sample_offset()
        .and_then(|offset| Ok(offset.monotonic_to_boottime(monotonic_now()?).as_nanos()))
        .unwrap_or(0);
    context.emit_stage(
        "clap_prompt",
        stage_fields([
            ("label", label.into()),
            ("elapsed_ms", elapsed_ms.into()),
            ("boottime_ns", boottime_ns.into()),
        ]),
    );
    obs.clap_marks.push(ClapPromptMark {
        label,
        boottime_ns,
        elapsed_ms,
    });
}

/// Забирает свежее показание тока батареи в мА для минутных снимков `endurance`.
pub(super) fn drain_latest_battery_ma(sampling: Option<&PowerSampling>, latest_ma: &mut Option<f64>) {
    let Some(sampling) = sampling else {
        return;
    };
    let mut buf: Vec<BatterySample> = Vec::new();
    sampling.drain_samples(&mut buf);
    if let Some(last) = buf.last()
        && let Some(current) = last.current
    {
        *latest_ma = Some((current.raw_microamps() as f64).abs() / 1_000.0);
    }
}

/// Фиксирует минутный снимок тепла/частоты/GPU/тока в `obs.minutes` и в `stage` logcat.
pub(super) fn record_minute_snapshot(
    context: &mut ScenarioContext<'_>,
    obs: &mut VideoProbeObservation,
    minute: u32,
    baseline_composed: u64,
    last_presentation: Option<&CameraPresentation>,
    thermal: ThermalSnapshot,
    battery_current_ma: Option<f64>,
) {
    let vf = last_presentation.and_then(|p| p.viewfinder.as_ref());
    let snap = VideoProbeMinuteSnapshot {
        minute,
        sensor_fps: obs.sensor_fps_end,
        frames_composed: vf.map_or(0, |v| v.video_probe.frames_composed.saturating_sub(baseline_composed)),
        drops_total: vf.map_or(0, |v| probe_drops_total(&v.video_probe)),
        isp_p50_ms: vf.and_then(|v| v.gpu_time.isp_dispatch.as_ref()).map(|g| millis(g.p50)),
        frame_total_p95_ms: vf.and_then(|v| v.gpu_time.frame_total.as_ref()).map(|g| millis(g.p95)),
        thermal_status: thermal.status,
        thermal_headroom: thermal.headroom,
        battery_current_ma,
    };
    context.emit_stage(
        "minute",
        stage_fields([
            ("minute", minute.into()),
            ("frames_composed", snap.frames_composed.into()),
            ("drops_total", snap.drops_total.into()),
            ("thermal", format!("{:?}", snap.thermal_status).into()),
        ]),
    );
    obs.minutes.push(snap);
}
