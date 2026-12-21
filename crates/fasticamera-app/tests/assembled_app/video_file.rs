//! Проверка видеофайла внешней программой `ffprobe`: файл читается как контейнер, кадры декодируются.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

use super::hevc::FFMPEG;

/// Путь `ffprobe`, как в остальных сквозных тестах записи.
const FFPROBE: &str = "/usr/bin/ffprobe";

/// Причина пропуска теста, если внешних программ нет (`None` — всё на месте).
pub fn external_tools_missing() -> Option<String> {
    [FFMPEG, FFPROBE]
        .into_iter()
        .find(|tool| !Path::new(tool).exists())
        .map(|tool| format!("нет {tool}: тест файла записи пропущен"))
}

/// Что `ffprobe` увидел в видеодорожке файла.
#[derive(Debug)]
pub struct VideoStreamFacts {
    pub codec_name: String,
    pub width: u64,
    pub height: u64,
    /// Кадры, которые удалось декодировать (`-count_frames`), а не число из заголовка.
    pub decoded_frames: u64,
    /// Видеопакеты контейнера.
    pub packets: u64,
}

/// Имя кодека звуковой дорожки файла (`pcm_s16le`, `pcm_s24le`, ...).
pub fn probe_audio_codec(file: &Path) -> String {
    let output = Command::new(FFPROBE)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output()
        .expect("ffprobe запускается");
    assert!(
        output.status.success(),
        "ffprobe прочёл звук файла {}: {}",
        file.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Разбирает видеодорожку файла. Падает с текстом ошибки `ffprobe`, если файл не читается как контейнер.
pub fn probe_video_stream(file: &Path) -> VideoStreamFacts {
    let output = Command::new(FFPROBE)
        .args([
            "-v",
            "error",
            "-count_frames",
            "-count_packets",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height,nb_read_frames,nb_read_packets",
            "-of",
            "json",
        ])
        .arg(file)
        .output()
        .expect("ffprobe запускается");
    assert!(
        output.status.success(),
        "ffprobe прочёл файл {}: {}",
        file.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("ответ ffprobe — JSON");
    let stream = report["streams"]
        .get(0)
        .unwrap_or_else(|| panic!("в файле есть видеодорожка: {report}"));
    // `ffprobe` отдаёт числа счётчиков строками.
    let number = |field: &str| -> u64 {
        stream[field]
            .as_str()
            .and_then(|text| text.parse().ok())
            .or_else(|| stream[field].as_u64())
            .unwrap_or_else(|| panic!("у дорожки есть поле {field}: {stream}"))
    };
    // Файл без единого кадра `ffprobe` описывает без счётчиков: это «ноль кадров», а не ошибка разбора.
    let counter_or_zero = |field: &str| -> u64 { if stream[field].is_null() { 0 } else { number(field) } };
    VideoStreamFacts {
        codec_name: stream["codec_name"].as_str().expect("имя кодека").to_owned(),
        width: number("width"),
        height: number("height"),
        decoded_frames: counter_or_zero("nb_read_frames"),
        packets: counter_or_zero("nb_read_packets"),
    }
}
