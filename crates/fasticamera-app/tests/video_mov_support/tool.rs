//! Инструмент агента на ПК (`scripts/flight_recorder.py`) и `ffprobe`, как их запускает человек: отдельными процессами
//! над готовыми файлами. Тест не подставляет ответы инструмента, а читает то, что он напечатал.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::hevc::FFPROBE;

/// Корень репозитория: `crates/fasticamera-app` → два уровня вверх.
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("у crate-а есть корень репозитория")
        .to_path_buf()
}

/// Нужные внешние программы есть (иначе сквозной тест пропускается явной строкой).
pub fn external_tools_missing() -> Option<String> {
    for tool in [super::hevc::FFMPEG, FFPROBE] {
        if !Path::new(tool).exists() {
            return Some(format!("нет {tool}"));
        }
    }
    match Command::new("python3").arg("--version").output() {
        Ok(output) if output.status.success() => None,
        _ => Some("нет python3".to_owned()),
    }
}

/// Аномалии «цена шага видео выше порога»: зависят от машины и нагрузки на общий GPU, а не от логики записи.
const STEP_COST_KINDS: [&str; 3] = ["slow_cpu_ns", "slow_wait_ns", "slow_gpu_total_ns"];
/// У этого стенда нет таблицы шума, поэтому шумодав обходится, а основа журнала пишет по сбросу «нет модели шума» на каждый кадр
/// (событие `denoise_reset`, E36). Инструмент собирает такие события при выключенном слое шумодава в ОДНУ находку; это штатное
/// следствие устройства стенда, а не дефект записи.
const BYPASSED_DENOISER_KINDS: [&str; 1] = ["event:denoise_reset_run"];

/// Допустимая в чистом прогоне находка: цена шага или сводный сброс обойдённого шумодава.
pub fn is_clean_run_finding(kind: &str) -> bool {
    STEP_COST_KINDS.contains(&kind) || BYPASSED_DENOISER_KINDS.contains(&kind)
}

/// Ответ одного запуска инструмента.
#[derive(Debug)]
pub struct ToolRun {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ToolRun {
    /// Печатает ответ для лога теста (`--nocapture`): это и есть то, что видит агент.
    pub fn print(&self, label: &str) {
        eprintln!("--- {label} (код {}) ---\n{}", self.exit_code, self.stdout.trim_end());
        if !self.stderr.trim().is_empty() {
            eprintln!("stderr: {}", self.stderr.trim_end());
        }
    }

    /// Ответ как JSON (запуск с `--json`).
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|error| panic!("{error}: {}", self.stdout))
    }
}

fn run_flight_recorder(arguments: &[&std::ffi::OsStr]) -> ToolRun {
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

/// `reconcile <журнал> --video <файл>`: текстовый ответ (его печатает тест) и JSON.
pub fn reconcile(journal: &Path, video: &Path, as_json: bool) -> ToolRun {
    let mut arguments: Vec<&std::ffi::OsStr> = vec![
        "reconcile".as_ref(),
        journal.as_ref(),
        "--video".as_ref(),
        video.as_ref(),
    ];
    if as_json {
        arguments.push("--json".as_ref());
    }
    run_flight_recorder(&arguments)
}

/// `anomalies <журнал> --limit 0`: все аномалии.
pub fn anomalies(journal: &Path, as_json: bool) -> ToolRun {
    let mut arguments: Vec<&std::ffi::OsStr> =
        vec!["anomalies".as_ref(), journal.as_ref(), "--limit".as_ref(), "0".as_ref()];
    if as_json {
        arguments.push("--json".as_ref());
    }
    run_flight_recorder(&arguments)
}

/// `lost <журнал> [--json]`: по каждому потерянному кадру окно соседей, активность систем по часам и подозреваемый.
pub fn lost(journal: &Path, as_json: bool) -> ToolRun {
    let mut arguments: Vec<&std::ffi::OsStr> = vec!["lost".as_ref(), journal.as_ref()];
    if as_json {
        arguments.push("--json".as_ref());
    }
    run_flight_recorder(&arguments)
}

/// `time <журнал> [--json]`: куда ушло время за всю запись (стадии, p50/p95/max).
pub fn time(journal: &Path, as_json: bool) -> ToolRun {
    let mut arguments: Vec<&std::ffi::OsStr> = vec!["time".as_ref(), journal.as_ref()];
    if as_json {
        arguments.push("--json".as_ref());
    }
    run_flight_recorder(&arguments)
}

/// `at <журнал> --file-time <сек> --video <файл> --frame-out <png> --json`.
pub fn at_file_time(journal: &Path, file_time_s: &str, video: &Path, frame_png: &Path) -> ToolRun {
    run_flight_recorder(&[
        "at".as_ref(),
        journal.as_ref(),
        "--file-time".as_ref(),
        file_time_s.as_ref(),
        "--video".as_ref(),
        video.as_ref(),
        "--frame-out".as_ref(),
        frame_png.as_ref(),
        "--json".as_ref(),
    ])
}

/// `at <журнал> --file-time <сек> --video <файл> --frame-out <png>`: текстовый ответ, как его читает человек (без
/// `--json`).
pub fn at_file_time_text(journal: &Path, file_time_s: &str, video: &Path, frame_png: &Path) -> ToolRun {
    run_flight_recorder(&[
        "at".as_ref(),
        journal.as_ref(),
        "--file-time".as_ref(),
        file_time_s.as_ref(),
        "--video".as_ref(),
        video.as_ref(),
        "--frame-out".as_ref(),
        frame_png.as_ref(),
    ])
}

/// `zones <журнал> --stage S --field F --file-time <сек>`: сетка зон одного поля сводки шейдера для кадра на этом
/// времени файла (текстовая таблица или `--json`).
pub fn zones_at_file_time(journal: &Path, stage: &str, field: &str, file_time_s: &str, as_json: bool) -> ToolRun {
    let mut arguments: Vec<&std::ffi::OsStr> = vec![
        "zones".as_ref(),
        journal.as_ref(),
        "--stage".as_ref(),
        stage.as_ref(),
        "--field".as_ref(),
        field.as_ref(),
        "--file-time".as_ref(),
        file_time_s.as_ref(),
    ];
    if as_json {
        arguments.push("--json".as_ref());
    }
    run_flight_recorder(&arguments)
}

/// `denoise <журнал> [--json]`: шумодав за всю запись — сбросы, провалы истории, совмещение, история.
pub fn denoise(journal: &Path, as_json: bool) -> ToolRun {
    let mut arguments: Vec<&std::ffi::OsStr> = vec!["denoise".as_ref(), journal.as_ref()];
    if as_json {
        arguments.push("--json".as_ref());
    }
    run_flight_recorder(&arguments)
}

/// `zones <журнал> --view plastic --file-time <сек> --json`: средний d2 принятых ячеек и чистка яркости по зонам кадра.
pub fn zones_plastic_at_file_time(journal: &Path, file_time_s: &str) -> ToolRun {
    run_flight_recorder(&[
        "zones".as_ref(),
        journal.as_ref(),
        "--view".as_ref(),
        "plastic".as_ref(),
        "--file-time".as_ref(),
        file_time_s.as_ref(),
        "--json".as_ref(),
    ])
}

/// `summary <журнал> --video-budget <отчёт> --json`: сводка журнала со сверкой счётчиков шумодава против отчёта.
pub fn summary_with_video_budget(journal: &Path, report: &Path) -> ToolRun {
    run_flight_recorder(&[
        "summary".as_ref(),
        journal.as_ref(),
        "--video-budget".as_ref(),
        report.as_ref(),
        "--json".as_ref(),
    ])
}

/// `stab-export <журнал> --from <с> --to <с> --out <вырезка> --json`: вырезка отрезка (секунды видеофайла) для повтора
/// стабилизатора на ПК вместе с прогревом перед ним.
pub fn stab_export(journal: &Path, from_file_s: &str, to_file_s: &str, out: &Path) -> ToolRun {
    run_flight_recorder(&[
        "stab-export".as_ref(),
        journal.as_ref(),
        "--from".as_ref(),
        from_file_s.as_ref(),
        "--to".as_ref(),
        to_file_s.as_ref(),
        "--out".as_ref(),
        out.as_ref(),
        "--json".as_ref(),
    ])
}

/// Все аномалии журнала: общее число и записи как есть.
#[derive(Debug)]
pub struct AnomalyReport {
    pub items: Vec<Value>,
}

impl AnomalyReport {
    /// Разбирает ответ `anomalies --json`; число в `total` обязано совпасть с числом записей (`--limit 0`).
    pub fn from_run(run: &ToolRun) -> Self {
        assert_eq!(run.exit_code, 0, "anomalies отработал: {} / {}", run.stdout, run.stderr);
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

    /// Счётчики по видам для печати в отчёт.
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

/// Пакет видеодорожки по `ffprobe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedPacket {
    pub pts_us: i64,
    pub size_bytes: u64,
    pub key_frame: bool,
}

/// Пакеты видеодорожки файла по порядку в файле.
pub fn probe_video_packets(file: &Path) -> Vec<ProbedPacket> {
    let output = Command::new(FFPROBE)
        .args(["-v", "error", "-select_streams", "v:0", "-show_packets", "-of", "json"])
        .arg(file)
        .output()
        .expect("ffprobe запускается");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let json: Value = serde_json::from_slice(&output.stdout).expect("ffprobe отдал JSON");
    json["packets"]
        .as_array()
        .expect("список пакетов")
        .iter()
        .map(|packet| {
            // `pts_time` — секунды с шестью знаками: у файла шкала времени 1 МГц, значит это ровно мкс.
            let seconds: f64 = packet["pts_time"].as_str().expect("pts_time").parse().expect("число");
            ProbedPacket {
                pts_us: (seconds * 1_000_000.0).round() as i64,
                size_bytes: packet["size"].as_str().expect("size").parse().expect("число"),
                key_frame: packet["flags"].as_str().expect("flags").contains('K'),
            }
        })
        .collect()
}

/// `summary <журнал>`: короткая сводка (для лога теста).
pub fn summary(journal: &Path) -> ToolRun {
    run_flight_recorder(&["summary".as_ref(), journal.as_ref()])
}
