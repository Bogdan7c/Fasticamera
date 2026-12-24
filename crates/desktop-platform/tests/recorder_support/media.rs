//! Чтение готового файла чужой реализацией: `ffprobe` и `ffmpeg`.

use std::path::Path;
use std::process::Command;

use shell_contract::ready_frame::ReadyFramePixels;

use super::picture;

fn run(program: &str, args: &[&str]) -> Vec<u8> {
    let output = Command::new(program)
        .args(args)
        .output()
        .expect("программа запускается");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{program} {args:?}: {stderr}");
    assert!(stderr.trim().is_empty(), "{program} {args:?} жалуется: {stderr}");
    output.stdout
}

fn path_text(file: &Path) -> &str {
    file.to_str().expect("путь теста — UTF-8")
}

/// Свойства первой дорожки вида `selector` (`v:0`, `a:0`) и метки её пакетов.
pub fn probe(file: &Path, selector: &str) -> serde_json::Value {
    let json = run(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            selector,
            "-count_frames",
            "-show_entries",
            "stream=codec_name,codec_tag_string,profile,pix_fmt,width,height,color_range,color_space,color_transfer,\
             color_primaries,nb_read_frames,sample_rate,channels,start_time,duration:packet=pts_time,flags",
            "-of",
            "json",
            path_text(file),
        ],
    );
    serde_json::from_slice(&json).expect("ffprobe отвечает JSON")
}

/// Метки кадров файла по возрастанию показа, секунды.
pub fn packet_times(probed: &serde_json::Value) -> Vec<f64> {
    probed["packets"]
        .as_array()
        .expect("пакеты")
        .iter()
        .map(|packet| packet["pts_time"].as_str().expect("метка").parse().expect("число"))
        .collect()
}

/// Декодирует весь файл без единой ошибки.
pub fn assert_decodes(file: &Path) {
    run(
        "ffmpeg",
        &["-v", "error", "-xerror", "-i", path_text(file), "-f", "null", "-"],
    );
}

/// Наименьший по кадрам PSNR декодированного файла к исходным картинкам, дБ.
pub fn worst_psnr(file: &Path, pixels: ReadyFramePixels, width: u32, height: u32, frames: u32) -> f64 {
    let pixel_format = match pixels {
        ReadyFramePixels::Nv12 => "nv12",
        ReadyFramePixels::P010 => "p010le",
    };
    let decoded = run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-xerror",
            "-i",
            path_text(file),
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pixel_format,
            "-",
        ],
    );
    let frame_bytes = pixels.frame_bytes(width, height).expect("размер кадра");
    assert_eq!(
        decoded.len(),
        frame_bytes * frames as usize,
        "число декодированных кадров"
    );
    let values = |bytes: &[u8]| -> Vec<f64> {
        match pixels {
            ReadyFramePixels::Nv12 => bytes.iter().map(|&value| f64::from(value)).collect(),
            ReadyFramePixels::P010 => bytes
                .chunks_exact(2)
                .map(|pair| f64::from(u16::from_le_bytes([pair[0], pair[1]]) >> 6))
                .collect(),
        }
    };
    let peak = match pixels {
        ReadyFramePixels::Nv12 => 255.0,
        ReadyFramePixels::P010 => 1023.0,
    };
    (0..frames)
        .map(|index| {
            let got = values(&decoded[frame_bytes * index as usize..][..frame_bytes]);
            let want = values(&picture(pixels, width, height, index));
            let squared: f64 = got.iter().zip(&want).map(|(a, b)| (a - b) * (a - b)).sum();
            let mean = squared / want.len() as f64;
            10.0 * (peak * peak / mean.max(1e-9)).log10()
        })
        .fold(f64::INFINITY, f64::min)
}

/// Звук файла как отсчёты левого канала 48 кГц (с учётом списка правок файла).
pub fn left_channel(file: &Path) -> Vec<i16> {
    let decoded = run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-xerror",
            "-i",
            path_text(file),
            "-map",
            "0:a:0",
            "-f",
            "s16le",
            "-ac",
            "2",
            "-ar",
            "48000",
            "-",
        ],
    );
    decoded
        .chunks_exact(4)
        .map(|frame| i16::from_le_bytes([frame[0], frame[1]]))
        .collect()
}
