//! Строка результата smoke-сценария: `FASTICAMERA_RESULT {json}` одной записью logcat.
//!
//! Это контракт с `scripts/device-smoke.sh`. Помещающийся в запись logcat отчёт идёт одной
//! строкой; длиннее — группой строк `FASTICAMERA_RESULT_PART` ([`crate::result_parts`]), которую
//! ПК собирает без потерь. Отчёт сверх предела частей заменяется отчётом об ошибке — тоже
//! валидной строкой, чтобы скрипт получил ясный провал, а не обрывок JSON.
//!
//! Там же — строка стадии наблюдающего сценария `FASTICAMERA_STAGE {json}`
//! (контракт с `scripts/smoke_driver.py`: на стадию скрипт отвечает действием на телефоне).

use crate::logging::record::LOGCAT_MAX_TEXT_BYTES;
use crate::logging::{LogPriority, emit_unfiltered};
use crate::result_parts::split_into_part_lines;
use crate::scenario::observing::StageLine;
use crate::scenario::{ScenarioOutcome, ScenarioReport};

/// Префикс строки результата в logcat.
pub const RESULT_LINE_PREFIX: &str = "FASTICAMERA_RESULT ";

/// Префикс строки стадии в logcat.
pub const STAGE_LINE_PREFIX: &str = "FASTICAMERA_STAGE ";

/// Собирает строку стадии. Стадия — несколько коротких полей, поэтому всегда помещается
/// в запись logcat; сбой сериализации даёт разбираемую строку с ошибкой.
pub fn format_stage_line(stage: &StageLine) -> String {
    let json = serde_json::to_string(stage).unwrap_or_else(|error| {
        serde_json::json!({"scenario": stage.scenario, "stage": "stage_serialization_failed", "error": error.to_string()})
            .to_string()
    });
    format!("{STAGE_LINE_PREFIX}{json}")
}

/// Пишет строку стадии в logcat мимо фильтра (как строку результата).
pub fn emit_stage_line(stage: &StageLine) {
    emit_unfiltered(LogPriority::Info, format_stage_line(stage));
}

/// Строки logcat одного итога сценария и JSON отчёта (его же Kotlin показывает на экране).
///
/// Короткий отчёт — одна прежняя строка `FASTICAMERA_RESULT {json}`; длинный — группа строк
/// `FASTICAMERA_RESULT_PART {...}` (протокол — в [`crate::result_parts`]). Кто хранит и повторяет
/// итог, работает с «строками результата» и формата частей не знает.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultLines {
    lines: Vec<String>,
    json: String,
}

impl ResultLines {
    /// Строки для записи в logcat, в порядке выдачи. Всегда не пусты.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// JSON отчёта целиком (при провале «не помещается» — JSON провала).
    pub fn json(&self) -> &str {
        &self.json
    }

    /// Итог одной строкой (прежний формат) или `None`, если он ушёл несколькими частями.
    pub fn single_line(&self) -> Option<&str> {
        match self.lines.as_slice() {
            [only_line] if only_line.starts_with(RESULT_LINE_PREFIX) => Some(only_line),
            _ => None,
        }
    }

    /// Выдаёт ВСЕ строки итога подряд (и первую выдачу, и каждый повтор — целой группой).
    pub fn write_all_to(&self, writer: &mut dyn ResultLineWriter) {
        for line in &self.lines {
            writer.write_line(line);
        }
    }
}

/// Куда уходят строки результата. В бою — logcat мимо фильтра, в тестах — запись в память.
pub trait ResultLineWriter: Send + std::fmt::Debug {
    fn write_line(&mut self, line: &str);
}

/// Пишет строки результата в logcat мимо фильтра уровней.
#[derive(Debug, Default, Clone, Copy)]
pub struct LogcatResultLineWriter;

impl ResultLineWriter for LogcatResultLineWriter {
    fn write_line(&mut self, line: &str) {
        emit_unfiltered(LogPriority::Info, line);
    }
}

/// Готовит строки итога: одна строка, если JSON помещается в запись logcat; иначе части;
/// сверх предела [`crate::result_parts::MAX_PARTED_JSON_BYTES`] — отчёт о провале («не помещается»).
pub fn format_result_lines(report: &ScenarioReport) -> ResultLines {
    let json = match serde_json::to_string(report) {
        Ok(json) => json,
        Err(error) => return failure_lines(report, format!("отчёт не сериализован: {error}")),
    };
    if json.len() <= max_single_line_json_bytes() {
        return ResultLines {
            lines: vec![format!("{RESULT_LINE_PREFIX}{json}")],
            json,
        };
    }
    match split_into_part_lines(&json) {
        Ok(lines) => ResultLines { lines, json },
        Err(error) => failure_lines(report, error.to_string()),
    }
}

/// Пишет строки результата в logcat мимо фильтра и возвращает JSON отчёта.
pub fn emit_result_line(report: &ScenarioReport) -> String {
    let result_lines = format_result_lines(report);
    result_lines.write_all_to(&mut LogcatResultLineWriter);
    result_lines.json
}

/// Сколько байт JSON помещается в одну строку `FASTICAMERA_RESULT {json}`.
fn max_single_line_json_bytes() -> usize {
    LOGCAT_MAX_TEXT_BYTES - RESULT_LINE_PREFIX.len()
}

/// Итог-провал с понятной причиной: короткий отчёт из двух строк, всегда одной строкой logcat.
fn failure_lines(report: &ScenarioReport, reason: String) -> ResultLines {
    let failure = ScenarioReport {
        scenario: report.scenario.clone(),
        outcome: ScenarioOutcome::Failed { error: reason },
    };
    // Отчёт из двух коротких строк сериализуется всегда; запасной JSON — на невозможный сбой,
    // чтобы скрипт всё равно получил разбираемую строку.
    let json = serde_json::to_string(&failure)
        .ok()
        .filter(|json| json.len() <= max_single_line_json_bytes())
        .unwrap_or_else(|| r#"{"scenario":"?","status":"failed","error":"result_line_serialization"}"#.to_owned());
    ResultLines {
        lines: vec![format!("{RESULT_LINE_PREFIX}{json}")],
        json,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result_parts::{MAX_PARTED_JSON_BYTES, RESULT_PART_PREFIX};

    fn passed(report: serde_json::Value) -> ScenarioReport {
        ScenarioReport {
            scenario: "hello".to_owned(),
            outcome: ScenarioOutcome::Passed { report },
        }
    }

    #[test]
    fn line_has_prefix_and_round_trips_json() {
        let lines = format_result_lines(&passed(serde_json::json!({"abi": "arm64-v8a"})));
        let line = lines.single_line().expect("короткий отчёт — одна строка");
        let payload = line.strip_prefix(RESULT_LINE_PREFIX).expect("префикс");
        assert_eq!(payload, lines.json());
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(parsed["status"], "passed");
        assert_eq!(parsed["report"]["abi"], "arm64-v8a");
    }

    #[test]
    fn stage_line_has_prefix_and_flat_fields() {
        let stage = StageLine {
            scenario: "permission",
            stage: "dialog_expected",
            fields: crate::scenario::observing::stage_fields([("attempt", 2.into())]),
        };
        let line = format_stage_line(&stage);
        let payload = line.strip_prefix(STAGE_LINE_PREFIX).expect("префикс");
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(
            parsed,
            serde_json::json!({"scenario": "permission", "stage": "dialog_expected", "attempt": 2})
        );
    }

    #[test]
    fn short_report_stays_one_prefixed_line() {
        let lines = format_result_lines(&passed(serde_json::json!({"abi": "arm64-v8a"})));
        let line = lines.single_line().expect("короткий отчёт — одна строка");
        assert_eq!(line, format!("{RESULT_LINE_PREFIX}{}", lines.json()));
        assert_eq!(lines.lines().len(), 1);
    }

    #[test]
    fn report_over_one_record_goes_by_parts_and_every_line_fits_logcat() {
        // Больше одной записи logcat, но меньше предела частей; русский текст и кавычки раздувают экранированием.
        let wordy = "отчёт \"видео\" путь C:\\clips ".repeat(300);
        let lines = format_result_lines(&passed(serde_json::json!({ "blob": wordy })));
        assert!(lines.single_line().is_none(), "длинный отчёт обязан идти частями");
        assert!(lines.lines().len() > 1);
        for line in lines.lines() {
            assert!(line.starts_with(RESULT_PART_PREFIX), "{line}");
            assert!(line.len() <= LOGCAT_MAX_TEXT_BYTES, "строка {} байт", line.len());
        }
        // JSON для экрана — полный отчёт, а не провал.
        let parsed: serde_json::Value = serde_json::from_str(lines.json()).expect("json");
        assert_eq!(parsed["status"], "passed");
        assert_eq!(parsed["report"]["blob"], wordy);
    }

    #[test]
    fn report_over_the_parts_limit_becomes_explicit_failure_line_within_limit() {
        let huge = "x".repeat(MAX_PARTED_JSON_BYTES);
        let lines = format_result_lines(&passed(serde_json::json!({ "blob": huge })));
        let line = lines.single_line().expect("провал — одна короткая строка");
        assert!(line.len() <= LOGCAT_MAX_TEXT_BYTES, "длина {}", line.len());
        let parsed: serde_json::Value = serde_json::from_str(lines.json()).expect("json");
        assert_eq!(parsed["scenario"], "hello");
        assert_eq!(parsed["status"], "failed");
        let error = parsed["error"].as_str().expect("error");
        assert!(error.contains("не помещается"), "{error}");
        assert!(error.contains("даже частями"), "{error}");
    }

    /// Пишущий в память приёмник строк: проверяет, что именно ушло «в logcat».
    #[derive(Debug, Default)]
    struct RecordingWriter(Vec<String>);

    impl ResultLineWriter for RecordingWriter {
        fn write_line(&mut self, line: &str) {
            self.0.push(line.to_owned());
        }
    }

    #[test]
    fn write_all_to_emits_every_line_in_order() {
        let lines = format_result_lines(&passed(serde_json::json!({ "blob": "ы".repeat(6_000) })));
        let mut writer = RecordingWriter::default();
        lines.write_all_to(&mut writer);
        assert!(writer.0.len() > 1);
        assert_eq!(writer.0, lines.lines());
    }
}
