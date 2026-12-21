//! Чтение журнала «чёрный ящик», который написало приложение теста: файлы `*.journal.jsonl` в его каталоге.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Сколько ждём, пока журнал дойдёт до итоговой строки (запись пишется отдельным потоком службы журнала).
const FOOTER_WAIT: Duration = Duration::from_secs(15);

/// Один файл журнала: строки по порядку.
pub struct JournalFile {
    pub path: PathBuf,
    pub lines: Vec<Value>,
}

impl JournalFile {
    /// Строки заданного вида (`camera_frame`, `video_step`, ...).
    pub fn of_kind(&self, kind: &str) -> Vec<&Value> {
        self.lines.iter().filter(|line| line["k"] == kind).collect()
    }

    /// Заголовок записи.
    pub fn header(&self) -> &Value {
        let header = self.lines.first().expect("в журнале есть строки");
        assert_eq!(header["k"], "header", "первая строка журнала — заголовок: {header}");
        header
    }

    /// Номера кадров камеры (`seq`), которые экран показал: тик ушёл на показ (`presented`/`deferred`) и назвал кадр.
    /// «Отложен» (`deferred`) — штатный исход показа на безэкранной цепочке ПК: показ принят, времени показа от
    /// драйвера нет.
    pub fn shown_camera_frame_numbers(&self) -> Vec<u64> {
        self.of_kind("screen_tick")
            .into_iter()
            .filter(|tick| matches!(tick["outcome"].as_str(), Some("presented" | "deferred")))
            .filter_map(|tick| tick["shown_seq"].as_u64())
            .collect()
    }

    /// Номера (`seq`) кадров камеры, дошедших до журнала.
    pub fn camera_frame_numbers(&self) -> Vec<u64> {
        self.of_kind("camera_frame")
            .into_iter()
            .filter_map(|frame| frame["seq"].as_u64())
            .collect()
    }

    /// Видеопакеты, записанные муксером в файл (дорожка `video`, исход `written`).
    pub fn video_packets_written(&self) -> usize {
        self.muxer_packets("video", "written")
    }

    /// Звуковые пакеты дорожки `audio` с заданным исходом муксера (`written`, `dropped_negative_pts`, ...).
    pub fn audio_packets(&self, outcome: &str) -> usize {
        self.muxer_packets("audio", outcome)
    }

    /// Пакеты муксера одной дорожки с одним исходом.
    fn muxer_packets(&self, track: &str, outcome: &str) -> usize {
        self.of_kind("muxer_packet")
            .into_iter()
            .filter(|packet| packet["track"] == track && packet["outcome"] == outcome)
            .count()
    }
}

/// Пути журналов в каталоге, по имени.
fn journal_paths(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(directory)
        .expect("каталог журнала читается")
        .map(|entry| entry.expect("запись каталога").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".journal.jsonl"))
        })
        .collect();
    paths.sort();
    paths
}

/// Читает один файл журнала; каждая строка обязана быть JSON.
fn read_file(path: &Path) -> JournalFile {
    let text = std::fs::read_to_string(path).expect("журнал читается");
    let lines = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect();
    JournalFile {
        path: path.to_path_buf(),
        lines,
    }
}

/// Все журналы каталога. Ждёт итоговую строку (`footer`) у каждого: без неё запись ещё идёт.
pub fn read_journals_when_complete(directory: &Path) -> Vec<JournalFile> {
    let deadline = Instant::now() + FOOTER_WAIT;
    loop {
        let files: Vec<JournalFile> = journal_paths(directory).iter().map(|path| read_file(path)).collect();
        let complete = !files.is_empty()
            && files
                .iter()
                .all(|file| file.lines.last().is_some_and(|line| line["k"] == "footer"));
        if complete || Instant::now() >= deadline {
            return files;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
