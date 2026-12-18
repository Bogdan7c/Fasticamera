//! Построчные файлы сцены (`*.jsonl`): запись с нарастающей суммой, чтение окном и поиск по времени.
//!
//! Файл читается небольшими кусками ([`LineCursor`]), а нужное место ищется делением пополам прямо по файлу
//! ([`find_first_at_or_after`]): минута гироскопа и звука не загружается в память целиком, и память
//! читателя не растёт с длиной сцены.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::error::{SceneReadError, SceneWriteError};
use super::files::ScenePlace;
use super::manifest::FileSeal;
use crate::crc32c::Crc32c;
use crate::sealed_json::{Checksum, JsonStyle, seal, unseal};

/// Сколько читается за раз при последовательном проходе.
const SEQUENTIAL_CHUNK_BYTES: usize = 64 * 1024;
/// Сколько читается за раз при поиске: строки датчиков короче 200 байт.
const SEARCH_CHUNK_BYTES: usize = 512;

/// Пишет запечатанные строки в конец файла и помнит длину и сумму всего файла: при закрытии сцены его не
/// приходится перечитывать.
#[derive(Debug)]
pub(crate) struct LineFileWriter {
    name: String,
    file: File,
    crc: Crc32c,
    bytes: u64,
}

impl LineFileWriter {
    pub(crate) fn create(directory: &Path, name: &str) -> Result<Self, SceneWriteError> {
        let file = create_new_file(directory, name)?;
        Ok(Self {
            name: name.to_owned(),
            file,
            crc: Crc32c::new(),
            bytes: 0,
        })
    }

    /// Дописывает строки одной записью: после сбоя процесса в файле либо целые строки, либо оборвана только
    /// последняя. После ОШИБКИ записи обрывка нет: файл укорочен до последней целой строки, и закрытая сцена
    /// остаётся целой до места, где накопитель отказал.
    pub(crate) fn append<Line: Serialize>(&mut self, lines: &[Line]) -> Result<(), SceneWriteError> {
        let mut text = Vec::new();
        for line in lines {
            let sealed = seal(line, JsonStyle::Line).map_err(|source| SceneWriteError::Serialize {
                place: ScenePlace::whole(&self.name),
                source,
            })?;
            text.extend_from_slice(&sealed);
            text.push(b'\n');
        }
        write_whole_or_nothing(&mut self.file, self.bytes, &text)
            .map_err(|source| SceneWriteError::from_io(ScenePlace::offset(&self.name, self.bytes), source))?;
        self.crc.update(&text);
        self.bytes += text.len() as u64;
        Ok(())
    }

    /// Дописывает готовые байты одной записью с теми же гарантиями, что у [`Self::append`]: после ошибки в файле
    /// нет обрывка. Так пишется файл полных ответов камеры: у него нет строк, но есть длина и сумма. Возвращает
    /// смещение, с которого легли байты.
    pub(crate) fn append_bytes(&mut self, bytes: &[u8]) -> Result<u64, SceneWriteError> {
        let offset = self.bytes;
        write_whole_or_nothing(&mut self.file, offset, bytes)
            .map_err(|source| SceneWriteError::from_io(ScenePlace::offset(&self.name, offset), source))?;
        self.crc.update(bytes);
        self.bytes += bytes.len() as u64;
        Ok(offset)
    }

    pub(crate) fn sync(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    pub(crate) fn file_seal(&self) -> FileSeal {
        FileSeal {
            name: self.name.clone(),
            bytes: self.bytes,
            crc32c: Checksum(self.crc.finalize()),
        }
    }
}

/// Файл, у которого можно отрезать хвост.
trait CutTail: Write {
    /// Оставляет первые `bytes` байт и ставит запись на новый конец.
    fn cut_tail(&mut self, bytes: u64) -> io::Result<()>;
}

impl CutTail for File {
    fn cut_tail(&mut self, bytes: u64) -> io::Result<()> {
        self.set_len(bytes)?;
        self.seek(SeekFrom::Start(bytes)).map(|_| ())
    }
}

/// Пишет `text` в конец файла длиной `bytes_before`. Если накопитель отказал посреди записи, отрезает то, что
/// успело попасть в файл. Возвращается ошибка записи, а не отрезания: если не удалось и оно, обрывок останется
/// в файле и его назовёт проверка — по сумме файла.
fn write_whole_or_nothing(file: &mut impl CutTail, bytes_before: u64, text: &[u8]) -> io::Result<()> {
    file.write_all(text)
        .map_err(|write_error| match file.cut_tail(bytes_before) {
            Ok(()) => write_error,
            Err(cut_error) => io::Error::new(
                write_error.kind(),
                format!("{write_error}; обрывок строки отрезать не удалось: {cut_error}"),
            ),
        })
}

/// Создаёт файл сцены; уже существующий — ошибка, а не молчаливая перезапись.
pub(crate) fn create_new_file(directory: &Path, name: &str) -> Result<File, SceneWriteError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))
        .map_err(|source| SceneWriteError::from_io(ScenePlace::whole(name), source))
}

/// Открытый на чтение построчный файл. Дёшево копируется: копии читают независимо друг от друга.
#[derive(Debug, Clone)]
pub(crate) struct LineFile {
    name: Arc<str>,
    file: Arc<File>,
    len: u64,
}

/// Построчный файл сцены, которого может не оказаться.
#[derive(Debug)]
pub(crate) enum OptionalFile {
    Present(LineFile),
    /// Запись оборвали раньше, чем файл завели: данных в нём и не было.
    NotCreated,
    /// Файл был, но пропал: данные потеряны, и молчать об этом нельзя.
    Missing,
}

/// Строка файла с её местом.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawLine {
    /// Байты строки без `\n`.
    pub text: Vec<u8>,
    /// Смещение строки в файле.
    pub offset: u64,
    pub place: ScenePlace,
    /// Строка кончается переводом строки. `false` — запись оборвана посреди неё.
    pub is_complete: bool,
}

impl RawLine {
    /// Проверяет печать строки и разбирает её.
    pub(crate) fn unseal<Line: DeserializeOwned>(&self) -> Result<Line, SceneReadError> {
        if !self.is_complete {
            return Err(SceneReadError::Damaged {
                place: self.place.clone(),
                message: "строка оборвана (нет перевода строки)".to_owned(),
            });
        }
        unseal(&self.text).map_err(|error| SceneReadError::unseal(self.place.clone(), &error))
    }

    fn end_offset(&self) -> u64 {
        self.offset + self.text.len() as u64 + u64::from(self.is_complete)
    }
}

impl LineFile {
    pub(crate) fn open(directory: &Path, name: &str) -> Result<Self, SceneReadError> {
        let to_error = |source| SceneReadError::io(ScenePlace::whole(name), source);
        let file = File::open(directory.join(name)).map_err(to_error)?;
        let len = file.metadata().map_err(to_error)?.len();
        Ok(Self {
            name: Arc::from(name),
            file: Arc::new(file),
            len,
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Отбрасывает хвост после последнего перевода строки: запись оборвали посреди строки. Сам файл не
    /// меняется, короче становится только видимая часть. Возвращает, сколько байт отброшено.
    pub(crate) fn drop_unfinished_line(&mut self) -> Result<u64, SceneReadError> {
        let mut window = vec![0u8; SEQUENTIAL_CHUNK_BYTES];
        let mut kept = 0u64;
        let mut end = self.len;
        // Ищем перевод строки с конца, окно за окном: обычно он в первом же окне.
        while end > 0 {
            let start = end.saturating_sub(window.len() as u64);
            let chunk = &mut window[..(end - start) as usize];
            crate::frame_bytes_reader::read_exact_from(&self.file, start, chunk)
                .map_err(|source| SceneReadError::io(ScenePlace::offset(&*self.name, start), source))?;
            if let Some(position) = chunk.iter().rposition(|byte| *byte == b'\n') {
                kept = start + position as u64 + 1;
                break;
            }
            end = start;
        }
        let dropped = self.len - kept;
        self.len = kept;
        Ok(dropped)
    }

    /// Проход с начала файла: у строк есть номера.
    pub(crate) fn lines(&self) -> LineCursor {
        self.cursor(0, SEQUENTIAL_CHUNK_BYTES, Some(1))
    }

    /// Проход с начала строки, найденной поиском: места строк — смещения.
    pub(crate) fn lines_from(&self, line_start: u64) -> LineCursor {
        self.cursor(line_start, SEQUENTIAL_CHUNK_BYTES, None)
    }

    fn cursor(&self, offset: u64, chunk_bytes: usize, first_line_number: Option<u64>) -> LineCursor {
        let window = FileWindow {
            file: Arc::clone(&self.file),
            position: offset,
            end: self.len,
        };
        LineCursor {
            name: Arc::clone(&self.name),
            input: BufReader::with_capacity(chunk_bytes, window),
            next_offset: offset,
            next_line_number: first_line_number,
        }
    }

    /// Первая строка, которая НАЧИНАЕТСЯ не раньше `offset`; `None` — таких нет.
    fn first_line_starting_at_or_after(&self, offset: u64) -> Result<Option<RawLine>, SceneReadError> {
        if offset == 0 {
            return self.cursor(0, SEARCH_CHUNK_BYTES, None).next().transpose();
        }
        // Байт перед `offset`: если это `\n`, строка начинается ровно в `offset`, иначе пропускаем остаток
        // чужой строки.
        let mut cursor = self.cursor(offset - 1, SEARCH_CHUNK_BYTES, None);
        match cursor.next().transpose()? {
            Some(rest) if rest.is_complete => cursor.next().transpose(),
            _ => Ok(None),
        }
    }
}

/// Последовательный проход по строкам; в памяти — одно окно файла.
#[derive(Debug)]
pub(crate) struct LineCursor {
    name: Arc<str>,
    input: BufReader<FileWindow>,
    next_offset: u64,
    /// Номер следующей строки; `None` — проход начат не с начала файла.
    next_line_number: Option<u64>,
}

impl Iterator for LineCursor {
    type Item = Result<RawLine, SceneReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        let offset = self.next_offset;
        let place = match self.next_line_number {
            Some(line_number) => ScenePlace::line(&*self.name, line_number),
            None => ScenePlace::offset(&*self.name, offset),
        };
        let mut text = Vec::new();
        let read = match self.input.read_until(b'\n', &mut text) {
            Ok(read) => read,
            Err(source) => return Some(Err(SceneReadError::io(place, source))),
        };
        if read == 0 {
            return None;
        }
        let is_complete = text.last() == Some(&b'\n');
        if is_complete {
            text.pop();
        }
        self.next_offset += read as u64;
        self.next_line_number = self.next_line_number.map(|line_number| line_number + 1);
        Some(Ok(RawLine {
            text,
            offset,
            place,
            is_complete,
        }))
    }
}

/// Кусок файла с собственным положением: общий курсор файла не трогается.
#[derive(Debug)]
struct FileWindow {
    file: Arc<File>,
    position: u64,
    end: u64,
}

impl Read for FileWindow {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let left = self.end.saturating_sub(self.position);
        let wanted = usize::try_from(left).unwrap_or(usize::MAX).min(output.len());
        if wanted == 0 {
            return Ok(0);
        }
        crate::frame_bytes_reader::read_exact_from(&self.file, self.position, &mut output[..wanted])?;
        self.position += wanted as u64;
        Ok(wanted)
    }
}

/// Где в упорядоченном файле проходит граница «раньше искомого / не раньше».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SearchHit {
    /// Начало последней строки с ключом меньше искомого (сосед слева).
    pub previous_line: Option<u64>,
    /// Начало первой строки с ключом не меньше искомого; равно длине файла, если таких нет.
    pub first_line: u64,
}

/// Делит файл пополам и находит первую строку, чей ключ не меньше `target`. Ключи обязаны не убывать.
pub(crate) fn find_first_at_or_after<Key: PartialOrd>(
    file: &LineFile,
    target: &Key,
    mut key_of: impl FnMut(&RawLine) -> Result<Key, SceneReadError>,
) -> Result<SearchHit, SceneReadError> {
    // Инвариант: все строки, начинающиеся до `low`, раньше искомой; первая строка, начинающаяся не раньше
    // `high`, — не раньше искомой. `low` всегда стоит на начале строки.
    let (mut low, mut high) = (0u64, file.len());
    let mut previous_line = None;
    while low < high {
        let middle = low + (high - low) / 2;
        let candidate = file
            .first_line_starting_at_or_after(middle)?
            .filter(|line| line.offset < high);
        match candidate {
            Some(line) if key_of(&line)? < *target => {
                low = line.end_offset();
                previous_line = Some(line.offset);
            }
            // Либо строка уже не раньше искомой, либо в правой половине строки не начинаются вовсе.
            _ => high = middle,
        }
    }
    Ok(SearchHit {
        previous_line,
        first_line: low,
    })
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct KeyLine {
        key: i64,
        /// Разная длина строк: середина файла попадает в разные места строк.
        filler: String,
    }

    /// Каталог живёт, пока жив тест.
    struct Fixture {
        directory: std::path::PathBuf,
        file: LineFile,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Уборка после теста; на результат не влияет.
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    fn fixture(label: &str, keys: &[i64]) -> Fixture {
        let directory = std::env::temp_dir().join(format!("raw-series-lines-{}-{label}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("каталог");
        let mut writer = LineFileWriter::create(&directory, "keys.jsonl").expect("файл");
        let lines: Vec<KeyLine> = keys
            .iter()
            .map(|&key| KeyLine {
                key,
                filler: "x".repeat((key.unsigned_abs() as usize * 7) % 900),
            })
            .collect();
        writer.append(&lines).expect("строки");
        let file = LineFile::open(&directory, "keys.jsonl").expect("открыть");
        Fixture { directory, file }
    }

    fn key_of(line: &RawLine) -> Result<i64, SceneReadError> {
        line.unseal::<KeyLine>().map(|line| line.key)
    }

    #[test]
    fn search_finds_the_same_place_as_a_full_scan_for_every_target() {
        let keys: Vec<i64> = (0..200).map(|step| step * 3 + step % 2).collect();
        let fixture = fixture("every-target", &keys);
        let all: Vec<(u64, i64)> = fixture
            .file
            .lines()
            .map(|line| line.map(|line| (line.offset, key_of(&line).expect("ключ"))))
            .collect::<Result<_, _>>()
            .expect("проход");
        for target in -2..=605 {
            let hit = find_first_at_or_after(&fixture.file, &target, key_of).expect("поиск");
            let position = all.partition_point(|(_, key)| *key < target);
            let expected_first = all.get(position).map_or(fixture.file.len(), |(offset, _)| *offset);
            let expected_previous = position.checked_sub(1).map(|index| all[index].0);
            assert_eq!(hit.first_line, expected_first, "цель {target}");
            assert_eq!(hit.previous_line, expected_previous, "сосед слева для цели {target}");
        }
    }

    /// Накопитель, на котором кончается место: принимает не больше `room` байт.
    struct FullStorage {
        written: Vec<u8>,
        room: usize,
    }

    impl Write for FullStorage {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let taken = bytes.len().min(self.room - self.written.len());
            if taken == 0 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.written.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl CutTail for FullStorage {
        fn cut_tail(&mut self, bytes: u64) -> io::Result<()> {
            self.written.truncate(usize::try_from(bytes).expect("длина"));
            Ok(())
        }
    }

    #[test]
    fn failed_append_leaves_only_whole_lines() {
        let mut storage = FullStorage {
            written: Vec::new(),
            room: 10,
        };
        write_whole_or_nothing(&mut storage, 0, b"first\n").expect("место есть");
        let error = write_whole_or_nothing(&mut storage, 6, b"second\n").expect_err("места нет");
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(storage.written, b"first\n", "обрывок второй строки отрезан");
    }

    /// Настоящий файл: после отрезания запись продолжается с нового конца, а не оставляет дыру из нулей.
    #[test]
    fn cut_file_continues_from_its_new_end() {
        let fixture = fixture("cut-tail", &[]);
        let path = fixture.directory.join("cut.txt");
        let mut file = File::create(&path).expect("файл");
        file.write_all(b"first\nsec").expect("запись");
        file.cut_tail(6).expect("отрезать");
        file.write_all(b"third\n").expect("запись");
        assert_eq!(std::fs::read(&path).expect("чтение"), b"first\nthird\n");
    }

    #[test]
    fn search_in_an_empty_file_points_to_its_end() {
        let fixture = fixture("empty", &[]);
        let hit = find_first_at_or_after(&fixture.file, &5, key_of).expect("поиск");
        assert_eq!(
            hit,
            SearchHit {
                previous_line: None,
                first_line: 0
            }
        );
    }

    #[test]
    fn line_places_are_numbers_from_the_start_and_offsets_after_a_search() {
        let fixture = fixture("places", &[1, 2, 3]);
        let lines: Vec<RawLine> = fixture.file.lines().collect::<Result<_, _>>().expect("проход");
        assert_eq!(lines[1].place, ScenePlace::line("keys.jsonl", 2));
        let after_search = fixture
            .file
            .lines_from(lines[1].offset)
            .next()
            .expect("строка")
            .expect("чтение");
        assert_eq!(after_search.text, lines[1].text);
        assert_eq!(after_search.place, ScenePlace::offset("keys.jsonl", lines[1].offset));
    }
}
