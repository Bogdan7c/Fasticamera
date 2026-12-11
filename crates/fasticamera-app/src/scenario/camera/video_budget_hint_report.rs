//! Короткая секция `performance_hint` отчёта `video-budget`: что с подсказкой системе (ADPF) о работе шага видео
//! (пакет P7 сессии video 11a, переключатель `render.video_path_ab.performance_hint`).
//!
//! Зачем она в отчёте. Замер «с подсказкой / без» ничего не доказывает, если подсказка на самом деле не дошла: сессия
//! могла не создаться (устройство не поддерживает), отчёты могли отвергаться. Секция показывает значение
//! переключателя, состояние сессии, сколько отчётов принято и какие цель и длительность ушли последними: по ним
//! видно, что система получила цель НИЖЕ фактической (`last_actual_ms` больше `target_ms`) и должна была поднять
//! частоты. Выключенный переключатель в отчёт не пишется (секция пуста и пропускается).
//!
//! Счётчики накопительные за жизнь процесса приложения (не за окно замера): запуск `video-budget` начинается с
//! чистого процесса, а нули в строке результата не печатаются.

use render_loop::config::VideoPerformanceHint;
use render_loop::thread::VideoStepHintStatus;
use serde::Serialize;

use super::video_budget_timing_report::duration_ms;

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// Подсказка системе по шагам видео: значение переключателя и фактическое состояние.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerformanceHintReport {
    /// Значение переключателя (`"off"` или `{"video_step":{"target_fraction":…}}`).
    pub mode: VideoPerformanceHint,
    /// Состояние сессии: `disabled`, `pending` (включено, сессия ещё не создавалась или взвод снят), `active`,
    /// `unsupported` (устройство не поддерживает), `failed` (создание отвергнуто системой).
    pub session: &'static str,
    /// Последняя цель длительности шага, мс (нет — сессии нет).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_ms: Option<f64>,
    /// Фактическая длительность (CPU + GPU) последнего отправленного отчёта, мс.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_actual_ms: Option<f64>,
    /// Сколько отчётов о шагах принято системой.
    pub reports_sent: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub sessions_created: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub session_create_failures: u64,
    /// Сколько раз цель менялась в живой сессии (смена частоты камеры).
    #[serde(skip_serializing_if = "is_zero")]
    pub target_updates: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub target_update_failures: u64,
    /// Отчёты, которые система отвергла.
    #[serde(skip_serializing_if = "is_zero")]
    pub report_failures: u64,
    /// Шаги с негодными числами (не отправлялись).
    #[serde(skip_serializing_if = "is_zero")]
    pub invalid_steps: u64,
}

impl Default for PerformanceHintReport {
    /// Выключено, сессии нет: то, что остаётся в отчёте по умолчанию и не печатается.
    fn default() -> Self {
        Self::of(&VideoStepHintStatus::default())
    }
}

impl PerformanceHintReport {
    /// Секция из состояния потока рендера.
    pub fn of(status: &VideoStepHintStatus) -> Self {
        Self {
            mode: status.mode,
            session: status.session.label(),
            target_ms: status.target.map(duration_ms),
            last_actual_ms: status.last_actual.map(duration_ms),
            reports_sent: status.reports_sent,
            sessions_created: status.sessions_created,
            session_create_failures: status.session_create_failures,
            target_updates: status.target_updates,
            target_update_failures: status.target_update_failures,
            report_failures: status.report_failures,
            invalid_steps: status.invalid_steps,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use render_loop::config::VideoStepTargetFraction;
    use render_loop::thread::AdpfSessionState;
    use serde_json::json;

    use super::*;

    fn enabled_status() -> VideoStepHintStatus {
        VideoStepHintStatus {
            mode: VideoPerformanceHint::VideoStep {
                target_fraction: VideoStepTargetFraction::new(0.63).expect("доля"),
            },
            session: AdpfSessionState::Active,
            target: Some(Duration::from_micros(10_500)),
            last_actual: Some(Duration::from_micros(14_250)),
            sessions_created: 1,
            reports_sent: 1_790,
            ..VideoStepHintStatus::default()
        }
    }

    #[test]
    fn an_active_session_shows_the_value_the_state_and_the_target_below_the_actual_duration() {
        let json = serde_json::to_value(PerformanceHintReport::of(&enabled_status())).expect("json");
        assert_eq!(
            json,
            json!({
                "mode": {"video_step": {"target_fraction": 0.63}},
                "session": "active",
                "target_ms": 10.5,
                "last_actual_ms": 14.25,
                "reports_sent": 1_790,
                "sessions_created": 1,
            }),
            "нулевые счётчики отказов не печатаются"
        );
    }

    #[test]
    fn an_unsupported_device_is_visible_in_the_report_with_its_failure_count() {
        let status = VideoStepHintStatus {
            session: AdpfSessionState::Unsupported,
            session_create_failures: 1,
            target: None,
            last_actual: None,
            reports_sent: 0,
            sessions_created: 0,
            ..enabled_status()
        };
        let json = serde_json::to_value(PerformanceHintReport::of(&status)).expect("json");
        assert_eq!(json["session"], "unsupported");
        assert_eq!(json["session_create_failures"], 1);
        assert_eq!(json["reports_sent"], 0);
        assert!(json.get("target_ms").is_none(), "{json}");
    }

    #[test]
    fn the_default_section_is_the_switched_off_one() {
        let report = PerformanceHintReport::default();
        assert_eq!(report.mode, VideoPerformanceHint::Off);
        assert_eq!(report.session, "disabled");
    }
}
