//! Настоящий HEVC для сквозного теста файла `.mov`: один короткий GOP из `ffmpeg` (libx265), разобранный на заголовки
//! (VPS/SPS/PPS) и кадры в формате Annex B. Тест кормит ими муксер по кругу, поэтому файл остаётся декодируемым:
//! каждый круг начинается с ключевого кадра с повторёнными заголовками.

use std::path::Path;
use std::process::Command;

/// Путь `ffmpeg`, как в остальных сквозных тестах записи.
pub const FFMPEG: &str = "/usr/bin/ffmpeg";
/// Путь `ffprobe`.
pub const FFPROBE: &str = "/usr/bin/ffprobe";

/// Размер картинки клипа: совпадает с целью подставного кодера (`ENCODER_EXTENT` теста).
pub const CLIP_WIDTH: u32 = 128;
pub const CLIP_HEIGHT: u32 = 72;
/// Размер картинки клипа и цели кодера. Умолчание стенда — `CLIP_WIDTH × CLIP_HEIGHT`; сценарию сводок шейдера нужна
/// цепочка шире (на 128×72 у хвоста 2×9 рабочих групп и сетка 4×4 урезалась бы до 2×4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipSize {
    pub width: u32,
    pub height: u32,
}

impl ClipSize {
    /// Размер клипа по умолчанию.
    pub const DEFAULT: Self = Self {
        width: CLIP_WIDTH,
        height: CLIP_HEIGHT,
    };
}

/// Длина GOP клипа: каждые 12 кадров идёт ключевой кадр.
pub const CLIP_GOP_FRAMES: usize = 12;

/// Типы NAL-единиц HEVC (H.265, таблица 7-1), нужные для разбора.
const NAL_VPS: u8 = 32;
const NAL_SPS: u8 = 33;
const NAL_PPS: u8 = 34;
/// NAL с номером меньше 32 несут слайсы картинки (VCL).
const FIRST_NON_VCL_NAL: u8 = 32;
/// Типы IRAP-слайсов (точки произвольного доступа): BLA, IDR, CRA.
const IRAP_NAL_RANGE: std::ops::RangeInclusive<u8> = 16..=21;

/// Один закодированный кадр: слайс картинки вместе со всем, что стояло перед ним (заголовки, SEI).
#[derive(Debug, Clone)]
pub struct HevcFrame {
    pub annex_b: Vec<u8>,
    pub is_key_frame: bool,
}

/// Клип из одного GOP: заголовки отдельно (для `set_video_codec_config`) и кадры по порядку.
#[derive(Debug, Clone)]
pub struct HevcClip {
    pub parameter_sets: Vec<u8>,
    pub frames: Vec<HevcFrame>,
}

impl HevcClip {
    /// Кадр для пакета номер `index`: клип крутится по кругу, первый кадр круга — ключевой.
    pub fn frame_for_packet(&self, index: usize) -> &HevcFrame {
        &self.frames[index % self.frames.len()]
    }
}

/// Кодирует клип в `scratch_dir`; `Err` с текстом — `ffmpeg` отказал (тест падает, а не пропускается молча).
pub fn generate_clip(scratch_dir: &Path) -> Result<HevcClip, String> {
    generate_clip_sized(scratch_dir, ClipSize::DEFAULT)
}

/// То же для клипа заданного размера.
pub fn generate_clip_sized(scratch_dir: &Path, size: ClipSize) -> Result<HevcClip, String> {
    let raw_path = scratch_dir.join("clip.h265");
    let output = Command::new(FFMPEG)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=size={}x{}:rate=60:duration=1", size.width, size.height),
            "-frames:v",
            &CLIP_GOP_FRAMES.to_string(),
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx265",
            // Без B-кадров порядок декодирования равен порядку показа: метки пакетов растут строго.
            "-x265-params",
            &format!("keyint={CLIP_GOP_FRAMES}:min-keyint={CLIP_GOP_FRAMES}:scenecut=0:bframes=0:repeat-headers=1:log-level=none"),
        ])
        .arg(&raw_path)
        .output()
        .map_err(|error| format!("ffmpeg не запускается: {error}"))?;
    if !output.status.success() {
        return Err(format!("ffmpeg отказал: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let bitstream = std::fs::read(&raw_path).map_err(|error| format!("поток ffmpeg не читается: {error}"))?;
    split_clip(&bitstream)
}

/// Разбирает поток Annex B на заголовки и кадры.
fn split_clip(bitstream: &[u8]) -> Result<HevcClip, String> {
    let mut parameter_sets = Vec::new();
    let mut frames = Vec::new();
    let mut pending_prefix: Vec<u8> = Vec::new();
    for unit in split_nal_units(bitstream) {
        let nal_type = nal_type_of(unit)?;
        if nal_type >= FIRST_NON_VCL_NAL {
            // Заголовки до первого слайса — это и есть конфигурация кодека; позже они едут вместе с кадром.
            if frames.is_empty() && matches!(nal_type, NAL_VPS | NAL_SPS | NAL_PPS) {
                parameter_sets.extend_from_slice(unit);
            }
            pending_prefix.extend_from_slice(unit);
        } else {
            pending_prefix.extend_from_slice(unit);
            frames.push(HevcFrame {
                annex_b: std::mem::take(&mut pending_prefix),
                is_key_frame: IRAP_NAL_RANGE.contains(&nal_type),
            });
        }
    }
    if parameter_sets.is_empty() {
        return Err("в потоке нет VPS/SPS/PPS".to_owned());
    }
    if frames.len() != CLIP_GOP_FRAMES {
        return Err(format!("ожидалось {CLIP_GOP_FRAMES} кадров, в потоке {}", frames.len()));
    }
    if !frames[0].is_key_frame {
        return Err("первый кадр клипа не ключевой".to_owned());
    }
    Ok(HevcClip { parameter_sets, frames })
}

/// Тип NAL-единицы по заголовку, который идёт сразу за стартовым кодом.
fn nal_type_of(unit: &[u8]) -> Result<u8, String> {
    let start_code_len = if unit.starts_with(&[0, 0, 0, 1]) { 4 } else { 3 };
    unit.get(start_code_len)
        .map(|header| (header >> 1) & 0x3F)
        .ok_or_else(|| "NAL-единица без заголовка".to_owned())
}

/// NAL-единицы потока вместе со стартовыми кодами (`00 00 01` или `00 00 00 01`).
fn split_nal_units(bitstream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 <= bitstream.len() {
        if bitstream[index..index + 3] == [0, 0, 1] {
            // Четырёхбайтовый стартовый код начинается на байт раньше.
            starts.push(if index > 0 && bitstream[index - 1] == 0 {
                index - 1
            } else {
                index
            });
            index += 3;
        } else {
            index += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(position, &start)| {
            let end = starts.get(position + 1).copied().unwrap_or(bitstream.len());
            &bitstream[start..end]
        })
        .collect()
}
