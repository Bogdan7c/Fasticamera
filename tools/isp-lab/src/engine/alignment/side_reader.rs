//! Второй читатель серии для вида «Совмещение»: показания гироскопа и прошлый кадр с диска.
//!
//! # Почему второй читатель, а не запрос к потоку `SeriesSource`
//! Поток чтения кадров упреждает: он держит очередь из следующих кадров, а каждый ответ — это кадр. Просьба «дай
//! гироскоп» или «дай кадр N−1» посреди упреждения перенаправила бы поток и сломала бы порядок, на который
//! рассчитаны остальные виды. Читатель серии — это открытые файлы и разобранный журнал, открыть второй дёшево, а
//! читают они один и тот же каталог без записи. Открывается он лениво, при первом спросе: пока вид «Совмещение» не
//! показан, второго читателя нет.

use std::path::PathBuf;
use std::time::Duration;

use raw_series::events::FrameIndex;
use raw_series::gyro::{GyroPolicy, GyroSlice};
use raw_series::reader::{RecordedFrame, SeriesReader};
use shell_contract::clock::BoottimeNanos;

/// Боковой читатель серии (см. модуль).
pub struct SideReader {
    directory: PathBuf,
    reader: Option<SeriesReader>,
}

impl SideReader {
    /// Читатель каталога серии; файлы открываются при первом спросе.
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            reader: None,
        }
    }

    /// Открыт ли читатель (файлы серии и разобранный журнал в памяти).
    pub fn is_open(&self) -> bool {
        self.reader.is_some()
    }

    /// Закрывает файлы и отпускает журнал; следующий спрос откроет читатель заново.
    pub fn close(&mut self) {
        self.reader = None;
    }

    fn reader(&mut self) -> Result<&mut SeriesReader, String> {
        if self.reader.is_none() {
            let opened = SeriesReader::open(&self.directory)
                .map_err(|error| format!("серия {}: {error}", self.directory.display()))?;
            self.reader = Some(opened);
        }
        self.reader
            .as_mut()
            .ok_or_else(|| "читатель серии не открылся".to_owned())
    }

    /// Кадр `index` с диска.
    pub fn frame(&mut self, index: u64) -> Result<RecordedFrame, String> {
        self.reader()?
            .read_frame(FrameIndex(index))
            .map_err(|error| format!("кадр {index}: {error}"))
    }

    /// Показания гироскопа за `[from, to]`; `max_gap` — наибольшая пауза между показаниями, которая ещё не дыра.
    pub fn gyro_between(
        &mut self,
        from: BoottimeNanos,
        to: BoottimeNanos,
        max_gap: Duration,
    ) -> Result<GyroSlice, String> {
        self.reader()?
            .gyro_between(from, to, GyroPolicy { max_gap })
            .map_err(|error| format!("гироскоп серии: {error}"))
    }
}
