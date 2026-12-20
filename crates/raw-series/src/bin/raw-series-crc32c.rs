//! `raw-series-crc32c <файл>` — CRC32C всех байтов файла: восемь цифр `0-9a-f` и перевод строки в stdout.
//!
//! Зачем отдельный бинарь: скрипт переноса сцен на ПК сверяет файлы с печатью из манифеста, а счёт на чистом
//! Python даёт ~12 МБ/с и держит GIL рядом с приёмом. Здесь тот же `raw_series::crc32c`, что у проверяющего
//! `raw-series-check` (аппаратная инструкция, где есть), процесс идёт мимо GIL. Собирается той же командой.
//!
//! Код выхода: 0 — сумма посчитана; 2 — неверные аргументы или файл не читается (причина в stderr).

use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use raw_series::crc32c::Crc32c;

/// Код выхода при любой ошибке (как у `raw-series-check` для нечитаемой записи).
const EXIT_FAILED: u8 = 2;
/// Сколько байт читаем из файла за раз: большой кусок — меньше системных вызовов на гигабайтах.
const READ_CHUNK_BYTES: usize = 4 * 1024 * 1024;

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(path), None) = (arguments.next().map(PathBuf::from), arguments.next()) else {
        eprintln!("использование: raw-series-crc32c <файл>");
        return ExitCode::from(EXIT_FAILED);
    };
    match checksum_of_file(&path) {
        Ok(checksum) => {
            println!("{checksum:08x}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("не удалось прочитать {}: {error}", path.display());
            ExitCode::from(EXIT_FAILED)
        }
    }
}

/// CRC32C файла целиком; файл читается кусками, в памяти он не держится.
fn checksum_of_file(path: &PathBuf) -> io::Result<u32> {
    checksum_of_reader(File::open(path)?, READ_CHUNK_BYTES)
}

/// CRC32C всего, что отдаёт `reader`, читая кусками по `chunk_bytes`: итог от нарезки не зависит.
fn checksum_of_reader<R: Read>(mut reader: R, chunk_bytes: usize) -> io::Result<u32> {
    let mut accumulator = Crc32c::new();
    let mut chunk = vec![0u8; chunk_bytes.max(1)];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            return Ok(accumulator.finalize());
        }
        accumulator.update(&chunk[..read]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Стандартная проверочная строка CRC32C.
    const CHECK_VECTOR: &[u8] = b"123456789";
    const CHECK_VECTOR_CRC32C: u32 = 0xE306_9283;

    /// Читатель, который сразу отказывает: так диск ломается посреди файла.
    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("диск отказал"))
        }
    }

    #[test]
    fn checksum_matches_the_standard_check_vector() {
        let checksum = checksum_of_reader(CHECK_VECTOR, READ_CHUNK_BYTES);
        assert_eq!(checksum.ok(), Some(CHECK_VECTOR_CRC32C));
    }

    #[test]
    fn checksum_does_not_depend_on_how_the_file_is_sliced() {
        let content: Vec<u8> = (0..10_000u32).map(|index| (index % 251) as u8).collect();
        let whole = checksum_of_reader(content.as_slice(), READ_CHUNK_BYTES).ok();
        let byte_by_byte = checksum_of_reader(content.as_slice(), 1).ok();
        let odd_slices = checksum_of_reader(content.as_slice(), 4093).ok();
        assert!(whole.is_some());
        assert_eq!(whole, byte_by_byte);
        assert_eq!(whole, odd_slices);
    }

    #[test]
    fn empty_input_has_the_zero_checksum() {
        assert_eq!(checksum_of_reader(&[][..], READ_CHUNK_BYTES).ok(), Some(0));
    }

    #[test]
    fn read_error_is_reported_not_swallowed() {
        let error = checksum_of_reader(FailingReader, READ_CHUNK_BYTES).err();
        assert_eq!(error.map(|error| error.to_string()), Some("диск отказал".to_string()));
    }

    #[test]
    fn missing_file_is_an_error() {
        let missing = PathBuf::from("/nonexistent/raw-series-crc32c-test-file");
        assert!(checksum_of_file(&missing).is_err());
    }
}
