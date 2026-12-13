//! Инструмент агента на ПК (`scripts/flight_recorder.py`), как его запускает человек: отдельным процессом над готовым
//! файлом журнала. Тест не подставляет ответы инструмента, а читает то, что он напечатал (`--json`).
//!
//! Нужен только `python3` (в отличие от `video_mov_support/tool.rs`, здесь нет видеофайла и `ffmpeg`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// Корень репозитория: `crates/fasticamera-app` → два уровня вверх.
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("у crate-а есть корень репозитория")
        .to_path_buf()
}

/// `Some(причина)`, если инструмент запустить нельзя (тест тогда осознанно пропускается строкой `SKIP`).
pub fn python_missing() -> Option<String> {
    match Command::new("python3").arg("--version").output() {
        Ok(output) if output.status.success() => None,
        _ => Some("нет python3".to_owned()),
    }
}

/// Ответ одного запуска инструмента.
#[derive(Debug)]
pub struct ToolRun {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ToolRun {
    /// Печатает ответ в лог теста (`--nocapture`): это и видит агент.
    pub fn print(&self, label: &str) {
        eprintln!("--- {label} (код {}) ---\n{}", self.exit_code, self.stdout.trim_end());
        if !self.stderr.trim().is_empty() {
            eprintln!("stderr: {}", self.stderr.trim_end());
        }
    }

    /// Ответ как JSON; код выхода обязан быть нулевым (иначе провал с текстом инструмента).
    pub fn json(&self) -> Value {
        assert_eq!(
            self.exit_code, 0,
            "инструмент отработал: {} / {}",
            self.stdout, self.stderr
        );
        serde_json::from_str(&self.stdout).unwrap_or_else(|error| panic!("{error}: {}", self.stdout))
    }
}

fn run(arguments: &[&OsStr]) -> ToolRun {
    let root = repository_root();
    let output = Command::new("python3")
        .arg(root.join("scripts/flight_recorder.py"))
        .args(arguments)
        .current_dir(&root)
        .output()
        .expect("python3 запускается");
    ToolRun {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// `exposure <журнал> --json`: цепочки «замер → предложение → запрос → кадр», задержки, запрошено/применено.
pub fn exposure(journal: &Path) -> ToolRun {
    run(&["exposure".as_ref(), journal.as_ref(), "--json".as_ref()])
}

/// `exposure <журнал> --per frame --json`: то же с таблицей по кадрам (строки `rows`).
pub fn exposure_per_frame(journal: &Path) -> ToolRun {
    run(&[
        "exposure".as_ref(),
        journal.as_ref(),
        "--per".as_ref(),
        "frame".as_ref(),
        "--json".as_ref(),
    ])
}

/// `white <журнал> --per frame --json`: белое по кадрам и смены состояния.
pub fn white_per_frame(journal: &Path) -> ToolRun {
    run(&[
        "white".as_ref(),
        journal.as_ref(),
        "--per".as_ref(),
        "frame".as_ref(),
        "--json".as_ref(),
    ])
}

/// `anomalies <журнал> --limit 0 --json`: все аномалии.
pub fn anomalies(journal: &Path) -> ToolRun {
    run(&[
        "anomalies".as_ref(),
        journal.as_ref(),
        "--limit".as_ref(),
        "0".as_ref(),
        "--json".as_ref(),
    ])
}

/// `zones <журнал> --stage S --field F --seq N --json`: зоны одного поля сводки шейдера у кадра `seq`.
pub fn zones_of_seq(journal: &Path, stage: &str, field: &str, seq: u64) -> ToolRun {
    let seq_text = seq.to_string();
    run(&[
        "zones".as_ref(),
        journal.as_ref(),
        "--stage".as_ref(),
        stage.as_ref(),
        "--field".as_ref(),
        field.as_ref(),
        "--seq".as_ref(),
        seq_text.as_ref(),
        "--json".as_ref(),
    ])
}

/// `summary <журнал> --three-a <раздел> --json`: сводка журнала со сверкой счётчиков 3A против раздела отчёта.
pub fn summary_with_three_a(journal: &Path, three_a_section: &Path) -> ToolRun {
    run(&[
        "summary".as_ref(),
        journal.as_ref(),
        "--three-a".as_ref(),
        three_a_section.as_ref(),
        "--json".as_ref(),
    ])
}

/// Аномалии журнала как список записей.
#[derive(Debug)]
pub struct AnomalyReport {
    pub items: Vec<Value>,
}

impl AnomalyReport {
    /// Разбирает ответ `anomalies --json`; `total` обязан совпасть с числом записей (`--limit 0`).
    pub fn from_run(run: &ToolRun) -> Self {
        let json = run.json();
        let items = json["anomalies"].as_array().expect("список аномалий").clone();
        assert_eq!(
            json["total"].as_u64(),
            u64::try_from(items.len()).ok(),
            "инструмент отдал все аномалии"
        );
        Self { items }
    }

    /// Аномалии вида `kind`.
    pub fn of_kind(&self, kind: &str) -> Vec<&Value> {
        self.items.iter().filter(|item| item["kind"] == kind).collect()
    }

    /// Виды и числа находок для печати в лог.
    pub fn kinds_summary(&self) -> String {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for item in &self.items {
            *counts
                .entry(item["kind"].as_str().unwrap_or("?").to_owned())
                .or_default() += 1;
        }
        format!("{counts:?}")
    }
}
