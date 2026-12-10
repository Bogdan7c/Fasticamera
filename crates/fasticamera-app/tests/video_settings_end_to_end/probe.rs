//! Вскрытие настоящего файла ролика `ffprobe`: контейнер, кодеки и параметры дорожек.
//! Файл пишет продуктовый Rust-муксер, поэтому здесь проверяется результат, а не вызов.

use std::path::Path;
use std::process::Command;

/// Путь к `ffprobe`: тот же, что у прочих сквозных тестов видео.
const FFPROBE: &str = "/usr/bin/ffprobe";

/// Что `ffprobe` увидел в файле.
#[derive(Debug)]
pub struct ProbedClip {
    /// Бренд контейнера: `qt  ` для `.mov`, `isom`/`mp42` для `.mp4`.
    pub major_brand: String,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<u64>,
}

pub fn probe_clip(path: &Path) -> ProbedClip {
    let output = Command::new(FFPROBE)
        .args(["-v", "error", "-show_format", "-show_streams", "-of", "json"])
        .arg(path)
        .output()
        .expect("ffprobe запускается");
    assert!(
        output.status.success(),
        "ffprobe не принял {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("ffprobe отдал JSON");
    let streams = json["streams"].as_array().expect("список дорожек");
    let of_kind = |kind: &str| streams.iter().find(|stream| stream["codec_type"] == kind);
    let text = |value: &serde_json::Value| value.as_str().expect("строка в ответе ffprobe").to_owned();
    ProbedClip {
        major_brand: text(&json["format"]["tags"]["major_brand"]),
        video_codec: text(&of_kind("video").expect("видеодорожка")["codec_name"]),
        audio_codec: of_kind("audio").map(|stream| text(&stream["codec_name"])),
        audio_channels: of_kind("audio").and_then(|stream| stream["channels"].as_u64()),
    }
}
