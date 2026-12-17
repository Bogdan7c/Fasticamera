//! Чтение байтов одного кадра из файла кадров: общее для серии (версия 1) и сцены (версия 2).

use std::fs::File;
use std::io;

use crate::crc32c::crc32c;
use crate::layout::FrameRegion;
use crate::reader::RecordedRegion;

/// Почему байтам кадра нельзя верить.
#[derive(Debug)]
pub(crate) enum FrameBytesReadError {
    Io(io::Error),
    /// Файл кончился раньше, чем кадр.
    Truncated,
    /// Байты есть, но сумма не сошлась.
    Damaged {
        actual: u32,
    },
}

/// Читает `output.len()` байт со смещения `offset` и сверяет их сумму.
///
/// Чтение идёт «с места», без общего курсора файла: один открытый файл можно читать из нескольких
/// потоков сразу (симулятору нужно упреждающее чтение в несколько потоков, E71).
pub(crate) fn read_checked_bytes(
    file: &File,
    offset: u64,
    expected_crc32c: u32,
    output: &mut [u8],
) -> Result<(), FrameBytesReadError> {
    read_exact_from(file, offset, output).map_err(|source| match source.kind() {
        io::ErrorKind::UnexpectedEof => FrameBytesReadError::Truncated,
        _ => FrameBytesReadError::Io(source),
    })?;
    let actual = crc32c(output);
    if actual == expected_crc32c {
        Ok(())
    } else {
        Err(FrameBytesReadError::Damaged { actual })
    }
}

#[cfg(unix)]
pub(crate) fn read_exact_from(file: &File, offset: u64, output: &mut [u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, output, offset)
}

/// Вне Unix чтения «с места» в общем виде нет: ветка нужна, чтобы crate собирался, и годится только для
/// чтения из одного потока (проект работает под Linux и Android).
#[cfg(not(unix))]
pub(crate) fn read_exact_from(mut file: &File, offset: u64, output: &mut [u8]) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(output)
}

/// Режет байты кадра на области в порядке манифеста. Длины областей в сумме равны длине кадра: это
/// проверено при открытии (`length == frame_bytes`).
pub(crate) fn split_into_regions(regions: &[FrameRegion], frame_bytes: &[u8]) -> Vec<RecordedRegion> {
    let mut offset = 0usize;
    regions
        .iter()
        .map(|region| {
            let length = region.bytes_per_frame as usize;
            let bytes = frame_bytes[offset..offset + length].to_vec();
            offset += length;
            RecordedRegion {
                name: region.name.clone(),
                kind: region.kind,
                rect: region.rect,
                row_stride_bytes: region.stored_row_bytes,
                rows: region.stored_rows,
                bytes,
            }
        })
        .collect()
}
