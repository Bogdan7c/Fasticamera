//! Отчёт и чистый вердикт smoke-сценария `video` (`11-video-settings-ui.md`):
//! проверка полного видео-интерфейса (`VIDEO` поповер, пауза/фото/зум, `Settings → Video ›`,
//! `LOG + View Assist + WAV .mov`, фронталка, `Dual-Cam PiP`), бюджета UI GPU ≤ 8,33 мс и `VVL = 0`.

use serde::Serialize;

use super::video_render_integrity::RenderRecordingIntegrity;
use super::video_ui_smoke_clips::ClipRecord;
use super::viewfinder_metrics::round2;
use crate::scenario::render_metrics::{StrictValidationVerdict, ValidationReportPart};

pub const MAX_UI_GPU_TIME_P95_MS: f64 = 8.33;
/// Сколько роликов обязан записать сценарий: `SDR`, `LOG + WAV .mov`, переворот в записи, `Dual-Cam`.
pub const EXPECTED_CLIPS: usize = 4;

/// Итог проверки validation (VVL) в отчёте: `release` не «проходит молча», а называет проверку неприменимой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationOutcome {
    /// `debug`: ошибок и предупреждений 0/0.
    Clean,
    /// `debug`: есть ошибки или предупреждения.
    Violated,
    /// `release`: validation выключена, проверка не применима.
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VideoUiStepRecord {
    pub name: &'static str,
    pub passed: bool,
    pub duration_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoUiSmokeReport {
    pub kind: &'static str,
    pub steps_passed: usize,
    pub steps_total: usize,
    pub steps: Vec<VideoUiStepRecord>,
    pub overlay_frames_drawn: u64,
    pub overlay_frames_failed: u64,
    pub overlay_source_failures: u64,
    pub overlay_limit_overflows: u64,
    pub ui_gpu_time_p95_ms: Option<f64>,
    pub validation: ValidationReportPart,
    /// Итог строгой проверки VVL: `clean` / `violated` (debug) или `not_applicable` (release).
    pub validation_outcome: ValidationOutcome,
    pub input_refusals: u64,
    pub recorded_uris: Vec<String>,
    pub still_uris: Vec<String>,
    /// Ролики с ожиданиями к ним: по ним `smoke_checks_video_ui.py` сверяет файлы после прогона.
    pub clips: Vec<ClipRecord>,
    /// Счётчики целостности записи рендера на конец прогона (накопительные за процесс) и итог старта последней записи.
    pub render_integrity: RenderRecordingIntegrity,
    pub violations: Vec<String>,
}

pub fn evaluate_video_ui_smoke(mut report: VideoUiSmokeReport) -> VideoUiSmokeReport {
    let mut violations = report.violations.clone();
    if report.steps_passed < report.steps_total {
        violations.push(format!(
            "пройдены не все шаги сценария video: {}/{}",
            report.steps_passed, report.steps_total
        ));
    }
    if report.input_refusals > 0 {
        violations.push(format!("потеряно вложений в экран: {}", report.input_refusals));
    }
    if report.overlay_frames_drawn == 0 {
        violations.push("overlay_frames_drawn == 0".to_owned());
    }
    if report.overlay_frames_failed > 0 {
        violations.push(format!("overlay_frames_failed == {}", report.overlay_frames_failed));
    }
    if report.overlay_source_failures > 0 {
        violations.push(format!("overlay_source_failures == {}", report.overlay_source_failures));
    }
    if report.overlay_limit_overflows > 0 {
        violations.push(format!("overlay_limit_overflows == {}", report.overlay_limit_overflows));
    }
    match report.ui_gpu_time_p95_ms {
        Some(p95) => {
            report.ui_gpu_time_p95_ms = Some(round2(p95));
            if p95 > MAX_UI_GPU_TIME_P95_MS {
                violations.push(format!("ui_gpu_time p95 {p95:.2} мс > {MAX_UI_GPU_TIME_P95_MS:.2} мс"));
            }
        }
        None => violations.push("ui_gpu_time_p95_ms не замерен".to_owned()),
    }
    match report.validation.strict_verdict() {
        StrictValidationVerdict::Violated(text) => {
            report.validation_outcome = ValidationOutcome::Violated;
            violations.push(text);
        }
        StrictValidationVerdict::Clean => report.validation_outcome = ValidationOutcome::Clean,
        StrictValidationVerdict::NotApplicable => report.validation_outcome = ValidationOutcome::NotApplicable,
    }
    if report.recorded_uris.len() != EXPECTED_CLIPS {
        violations.push(format!(
            "ожидалось ровно {EXPECTED_CLIPS} записанных видеофайла, получили {}",
            report.recorded_uris.len()
        ));
    }
    // Каждый записанный файл обязан иметь ожидания; адреса в `clips` и в журнале совпадают по порядку.
    let clip_uris: Vec<&String> = report.clips.iter().map(|clip| &clip.uri).collect();
    let journal_uris: Vec<&String> = report.recorded_uris.iter().collect();
    if clip_uris != journal_uris {
        violations.push(format!(
            "ролики шагов {clip_uris:?} не совпадают с журналом записи {journal_uris:?}"
        ));
    }
    if report.still_uris.is_empty() {
        violations.push("фото из записи: в журнале нет ни одного нового снимка".to_owned());
    }
    report.violations = violations;
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu_services::ValidationState;
    use crate::scenario::camera::video_ui_smoke_clips::{ClipExpectation, ContainerKind, TransferExpectation};
    use std::collections::BTreeMap;

    fn clip(uri: &str) -> ClipRecord {
        ClipRecord {
            uri: uri.to_owned(),
            expect: ClipExpectation {
                step: "record",
                container: ContainerKind::Mp4,
                video_codec: "hevc",
                pix_fmt: "yuv420p",
                transfer: TransferExpectation::Sdr,
                width: 3840,
                height: 2160,
                fps: 60,
                max_fps: None,
                audio_codec: "aac",
            },
        }
    }

    fn uris() -> Vec<String> {
        (1..=4)
            .map(|n| format!("content://media/external/video/media/{n}"))
            .collect()
    }

    fn sample_report() -> VideoUiSmokeReport {
        VideoUiSmokeReport {
            kind: "video",
            steps_passed: 7,
            steps_total: 7,
            steps: Vec::new(),
            overlay_frames_drawn: 120,
            overlay_frames_failed: 0,
            overlay_source_failures: 0,
            overlay_limit_overflows: 0,
            ui_gpu_time_p95_ms: Some(1.42),
            validation: ValidationReportPart {
                mode: ValidationState::Enabled,
                errors: 0,
                warnings: 0,
                known_deviations: BTreeMap::new(),
            },
            validation_outcome: ValidationOutcome::Clean,
            input_refusals: 0,
            recorded_uris: uris(),
            still_uris: vec!["content://media/external/images/media/1".into()],
            clips: uris().iter().map(|uri| clip(uri)).collect(),
            render_integrity: RenderRecordingIntegrity::default(),
            violations: Vec::new(),
        }
    }

    #[test]
    fn clean_report_passes() {
        let evaluated = evaluate_video_ui_smoke(sample_report());
        assert!(evaluated.violations.is_empty(), "{:?}", evaluated.violations);
        assert_eq!(evaluated.validation_outcome, ValidationOutcome::Clean);
    }

    #[test]
    fn budget_regression_is_caught() {
        let mut slow = sample_report();
        slow.ui_gpu_time_p95_ms = Some(9.5);
        assert!(
            evaluate_video_ui_smoke(slow)
                .violations
                .iter()
                .any(|v| v.contains("9.50"))
        );
    }

    #[test]
    fn vvl_warnings_fail_a_debug_run_and_release_is_reported_as_not_applicable() {
        let mut warned = sample_report();
        warned.validation.warnings = 2;
        let evaluated = evaluate_video_ui_smoke(warned);
        assert_eq!(evaluated.validation_outcome, ValidationOutcome::Violated);
        assert!(evaluated.violations.iter().any(|v| v.contains("предупреждений 2")));

        let mut release = sample_report();
        release.validation.mode = ValidationState::Disabled;
        let evaluated = evaluate_video_ui_smoke(release);
        assert_eq!(evaluated.validation_outcome, ValidationOutcome::NotApplicable);
        assert!(evaluated.violations.is_empty());
    }

    #[test]
    fn missing_clip_missing_still_and_mismatched_expectations_are_violations() {
        let mut missing_clip = sample_report();
        missing_clip.recorded_uris.pop();
        assert!(!evaluate_video_ui_smoke(missing_clip).violations.is_empty());

        let mut no_still = sample_report();
        no_still.still_uris.clear();
        assert!(
            evaluate_video_ui_smoke(no_still)
                .violations
                .iter()
                .any(|v| v.contains("фото из записи"))
        );

        let mut mismatched = sample_report();
        mismatched.clips.pop();
        assert!(
            evaluate_video_ui_smoke(mismatched)
                .violations
                .iter()
                .any(|v| v.contains("не совпадают"))
        );
    }
}
