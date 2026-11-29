//! Долговечность записи: «данные реально на носителе», а не в кэше ядра.
//!
//! `std::io::Write::flush` у файла ничего не делает (он не буферизует), поэтому при закрытии
//! серии нужна явная операция «сбросить на носитель» ([`DurableWrite::sync_to_storage`]) и для
//! файлов, и для приёмника байт кадров, который подставляет порт рекордера. Итог серии в
//! `series.json` переписывается только после неё: иначе после сбоя питания манифест говорил бы
//! «завершена», а хвост `frames.bin` пропал бы.
//!
//! Цена: сброс хвоста серии (до ~2,8 ГБ при 4K60 RAW) на телефоне измерен зондом в 0,08–2 с.
//! Это допустимо: сброс идёт один раз, после окончания серии, когда кадры больше не пишутся.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use crate::frames_io::{FramesWriteMode, WriteAlignment};

/// Приёмник байт, который умеет сбросить записанное на носитель.
pub trait DurableWrite: Write {
    /// Дожидается, пока записанные байты окажутся на носителе (`fsync`). `Err` — данным нельзя
    /// верить: вызывающий не вправе объявлять серию завершённой.
    fn sync_to_storage(&mut self) -> io::Result<()>;

    /// Требование приёмника к адресам, длинам и смещениям записей. По умолчанию — никакого:
    /// обычный файл через кэш ядра. Приёмник с `O_DIRECT` возвращает [`WriteAlignment::Block`]:
    /// писатель обязан тогда присылать записи, кратные блоку (см. [`crate::frames_io`]).
    fn alignment(&self) -> WriteAlignment {
        WriteAlignment::Unaligned
    }

    /// Как приёмник пишет на самом деле (для манифеста серии). По умолчанию — через кэш ядра.
    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::buffered("обычный файл через кэш ядра")
    }
}

impl DurableWrite for File {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

/// `Box<dyn DurableWrite + Send>` — приёмник порта рекордера.
impl<Sink: DurableWrite + ?Sized> DurableWrite for Box<Sink> {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        (**self).sync_to_storage()
    }

    fn alignment(&self) -> WriteAlignment {
        (**self).alignment()
    }

    fn write_mode(&self) -> FramesWriteMode {
        (**self).write_mode()
    }
}

/// Сбрасывает буфер приёмника и затем записанное на носитель.
pub(crate) fn flush_and_sync(sink: &mut impl DurableWrite) -> io::Result<()> {
    sink.flush()?;
    sink.sync_to_storage()
}

/// `fsync` каталога: без него после сбоя питания созданный/переименованный файл (`series.json`
/// после `rename`, новые `frames.bin`) может пропасть из каталога, хотя его данные записаны.
#[cfg(unix)]
pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

/// Вне Unix каталог открыть как файл нельзя; проект собирается под Linux/Android, эта ветка
/// нужна лишь чтобы crate собирался на других системах.
#[cfg(not(unix))]
pub(crate) fn sync_directory(_directory: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn syncing_an_existing_directory_succeeds() {
        assert!(sync_directory(&std::env::temp_dir()).is_ok());
    }

    #[test]
    fn syncing_a_missing_directory_is_an_error_not_a_silent_success() {
        let missing = std::env::temp_dir().join("raw-series-durable-no-such-directory-8f3a");
        let error = sync_directory(&missing).expect_err("каталога нет");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
