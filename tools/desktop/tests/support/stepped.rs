//! Стенд пошаговых прогонов: синтетическая сцена с подложенным журналом и инструмент, запущенный отдельным
//! процессом, как его запускает агент.

use std::path::{Path, PathBuf};
use std::process::Command;

use fasticamera_desktop::test_dirs::ScratchDir;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticTruth};
use serde_json::Value;

use super::gpu_skip_allowed;
use super::scene_app::json_lines;
use super::scenes::{SceneSpec, write_scene_from};

/// Инструмент, который проверяется.
pub const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");
/// Журнал приложения в папке прогона.
pub const JOURNAL: &str = "run.journal.jsonl";
/// Снимок первого кадра синтетической сцены и её период: действия и записи ссылаются на метки кадров.
const FIRST_FRAME_NS: i64 = 5_000_000_000;
pub const FRAME_PERIOD_NS: i64 = 16_666_667;

/// Метка сенсора кадра сцены с этим номером.
pub fn stamp(frame: i64) -> i64 {
    FIRST_FRAME_NS + frame * FRAME_PERIOD_NS
}

/// Синтетическая сцена на диске.
pub struct Scene {
    pub scratch: ScratchDir,
    pub path: PathBuf,
    pub truth: SyntheticTruth,
}

impl Scene {
    /// Сцена с этими действиями съёмки и текстом журнала.
    pub fn write(label: &str, acts: Vec<SyntheticAct>, journal: String) -> Self {
        let spec = SceneSpec {
            journal: Some(journal),
            ..SceneSpec::acts(acts)
        };
        Self::write_spec(label, spec)
    }

    /// Сцена по полному описанию.
    pub fn write_spec(label: &str, spec: SceneSpec) -> Self {
        let scratch = ScratchDir::new(label).expect("папка");
        let path = scratch.path().join("scene");
        let truth = write_scene_from(&path, label, spec);
        Self { scratch, path, truth }
    }

    /// Команда инструмента над этой сценой.
    pub fn tool(&self, command: &str, extra: &[&str]) -> Command {
        let mut tool = Command::new(TOOL);
        tool.arg(command).arg("--scene").arg(&self.path).args(extra);
        tool
    }

    /// Играет сцену в папку `name`; `None` — видеокарты нет и пропуск разрешён.
    pub fn play(&self, name: &str, extra: &[&str]) -> Option<Run> {
        let directory = self.scratch.path().join(name);
        let output = self
            .tool("play", extra)
            .arg("--run-dir")
            .arg(&directory)
            .output()
            .expect("инструмент запускается");
        let errors = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() && errors.contains("видеокарта не поднялась") && gpu_skip_allowed()
        {
            eprintln!("ПРОПУСК: нет GPU");
            return None;
        }
        assert!(output.status.success(), "play {name}: {errors}");
        Some(Run {
            summary: serde_json::from_slice(&output.stdout).expect("итог — JSON"),
            directory,
        })
    }
}

/// Папка сыгранного прогона и его итог.
pub struct Run {
    pub directory: PathBuf,
    pub summary: Value,
}

impl Run {
    /// Строки файла прогона.
    pub fn lines(&self, file: &str) -> Vec<Value> {
        json_lines(&self.directory.join(file))
    }

    /// Журнал приложения по порядку событий (строки в файле лежат пачками).
    pub fn journal(&self) -> Vec<Value> {
        let mut lines = self.lines(JOURNAL);
        lines.sort_by_key(|line| line["n"].as_u64());
        lines
    }

    /// Кадры материала, дошедшие до приложения: (метка на часах ПК, метка в сцене).
    pub fn material(&self) -> Vec<(i64, i64)> {
        self.lines("replay.jsonl")
            .iter()
            .filter(|line| line["kind"] == "frame" && line["repeat"].is_null() && line["outcome"] == "delivered")
            .map(|line| (line["pc_ns"].as_i64().unwrap(), line["scene_ns"].as_i64().unwrap()))
            .collect()
    }
}

/// Сверяет две папки той же командой, что агент.
pub fn assert_same(first: &Path, second: &Path) {
    let output = Command::new(TOOL)
        .arg("compare")
        .arg(first)
        .arg(second)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    assert_eq!(report["verdict"], "match", "{report:#}");
    assert_eq!(output.status.code(), Some(0));
    let compared = |name: &str| {
        report["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["name"] == name)
            .and_then(|file| file["left_lines"].as_u64())
            .unwrap_or(0)
    };
    // «Совпали» обязано значить «было что сравнивать».
    assert!(compared("screen-sums.jsonl") > 30, "{report:#}");
    assert!(compared(JOURNAL) > 100, "{report:#}");
}
