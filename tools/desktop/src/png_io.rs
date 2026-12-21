//! Запись и чтение PNG снимков экрана (RGBA8).
//!
//! Снимок экрана приходит из приложения готовой картинкой `ScreenImage` (RGBA8 построчно сверху вниз). Файл —
//! «путь картинки сравнения» (E67): по нему агент и человек сверяют экран с эталоном. Поэтому запись атомарная:
//! сначала временный файл рядом, затем переименование — читатель никогда не увидит половину картинки.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

use gpu_vulkan::swapchain::ScreenImage;

/// Сколько байт занимает один пиксель RGBA8.
const BYTES_PER_PIXEL: usize = 4;

/// Расширение временного файла записи (не `.png`, чтобы читатель папки снимков его не принял за снимок).
const TEMP_SUFFIX: &str = "partial";

/// Почему PNG не записан или не прочитан.
#[derive(Debug, thiserror::Error)]
pub enum PngError {
    /// Размер байтов не сходится с шириной и высотой.
    #[error("картинка {width}x{height} должна занимать {expected} байт, а в ней {actual}")]
    BadLength {
        /// Ширина, пикселей.
        width: u32,
        /// Высота, пикселей.
        height: u32,
        /// Сколько байт нужно.
        expected: usize,
        /// Сколько байт пришло.
        actual: usize,
    },
    /// Файл не создан, не записан или не переименован.
    #[error("файл {path}: {source}")]
    Io {
        /// Путь к файлу.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Кодировщик PNG отказал.
    #[error("запись PNG {path}: {source}")]
    Encode {
        /// Путь к файлу.
        path: PathBuf,
        /// Причина.
        source: png::EncodingError,
    },
    /// Файл не разобран как PNG.
    #[error("чтение PNG {path}: {source}")]
    Decode {
        /// Путь к файлу.
        path: PathBuf,
        /// Причина.
        source: png::DecodingError,
    },
    /// PNG не RGBA8: инструмент пишет только такие и других не читает.
    #[error("PNG {path} не RGBA8 ({color:?}, {depth:?}), а инструмент читает только RGBA8")]
    UnsupportedFormat {
        /// Путь к файлу.
        path: PathBuf,
        /// Цветовая модель файла.
        color: png::ColorType,
        /// Глубина цвета файла.
        depth: png::BitDepth,
    },
}

/// Прочитанный PNG: пиксели RGBA8 построчно сверху вниз.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPng {
    /// Ширина, пикселей.
    pub width: u32,
    /// Высота, пикселей.
    pub height: u32,
    /// `width * height * 4` байт.
    pub rgba8: Vec<u8>,
}

/// Записывает снимок экрана в PNG по пути `path` (файл заменяется целиком).
pub fn write_png(path: &Path, image: &ScreenImage) -> Result<(), PngError> {
    let expected = (image.width as usize)
        .saturating_mul(image.height as usize)
        .saturating_mul(BYTES_PER_PIXEL);
    if image.rgba8.len() != expected {
        return Err(PngError::BadLength {
            width: image.width,
            height: image.height,
            expected,
            actual: image.rgba8.len(),
        });
    }
    let temp_path = path.with_extension(format!(
        "{}.{TEMP_SUFFIX}",
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("png")
    ));
    let written = encode_to_file(&temp_path, image);
    match written {
        Ok(()) => std::fs::rename(&temp_path, path).map_err(|source| PngError::Io {
            path: path.to_path_buf(),
            source,
        }),
        Err(error) => {
            // Недописанный временный файл не оставляем; сама ошибка записи важнее ошибки уборки.
            if let Err(cleanup) = std::fs::remove_file(&temp_path) {
                tracing::warn!(path = %temp_path.display(), %cleanup, "временный файл снимка не удалён");
            }
            Err(error)
        }
    }
}

fn encode_to_file(path: &Path, image: &ScreenImage) -> Result<(), PngError> {
    let io_error = |source| PngError::Io {
        path: path.to_path_buf(),
        source,
    };
    let encode_error = |source| PngError::Encode {
        path: path.to_path_buf(),
        source,
    };
    let file = File::create(path).map_err(io_error)?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(encode_error)?;
    writer.write_image_data(&image.rgba8).map_err(encode_error)?;
    writer.finish().map_err(encode_error)
}

/// Читает PNG RGBA8 (снимки инструмента) для сравнения в проверках.
pub fn read_png(path: &Path) -> Result<DecodedPng, PngError> {
    let decode_error = |source| PngError::Decode {
        path: path.to_path_buf(),
        source,
    };
    let file = File::open(path).map_err(|source| PngError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut reader = png::Decoder::new(BufReader::new(file))
        .read_info()
        .map_err(decode_error)?;
    let (color, depth) = reader.output_color_type();
    if (color, depth) != (png::ColorType::Rgba, png::BitDepth::Eight) {
        return Err(PngError::UnsupportedFormat {
            path: path.to_path_buf(),
            color,
            depth,
        });
    }
    let mut rgba8 = vec![0_u8; reader.output_buffer_size().unwrap_or(0)];
    let frame = reader.next_frame(&mut rgba8).map_err(decode_error)?;
    rgba8.truncate(frame.buffer_size());
    Ok(DecodedPng {
        width: frame.width,
        height: frame.height,
        rgba8,
    })
}
