//! Файлы файл кадров для [`crate::FileFramesStorage`]: прямая запись (`O_DIRECT`) и запасной
//! вариант через кэш ядра.
//!
//! # Зачем `O_DIRECT`
//! Обычный `write()` 15,7 МБ кадра идёт через страничный кэш ядра: при работающем видоискателе на телефоне
//! это p50 19 мс и p95 37 мс на кадр при бюджете 16,7 мс (60 к/с). Запись `O_DIRECT` (DMA из буфера во
//! флеш) держится в 13–20 мс ровно. Цена — требование выравнивания: адрес буфера, длина и смещение
//! кратны размеру логического блока. Этим занимается писатель сцены (`raw-series`), приёмник лишь
//! сообщает [`DIRECT_IO_BLOCK_BYTES`] через `DurableWrite::alignment`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::Path;

use raw_series::{DurableWrite, FramesWriteMode, WriteAlignment};

/// Кратность записей при `O_DIRECT`, байт. 4096 — размер блока ФС и страницы на Android (f2fs/ext4):
/// кратность ей удовлетворяет и логическому блоку устройства (512 или 4096). Точнее (через `statx`
/// `STATX_DIOALIGN`) не уточняем: на устройстве владельца 4096 подтверждено замером, а запас по
/// выравниванию стоит лишь добивки хвоста кадра (до 4 КиБ из 15 МиБ).
pub const DIRECT_IO_BLOCK_BYTES: NonZeroUsize = match NonZeroUsize::new(4096) {
    Some(block) => block,
    None => unreachable!(),
};

/// Открывает файл кадров сегмента сцены: прямой путь, а если файловая система его не принимает — через кэш.
///
/// Отказ именно `EINVAL` на открытии с `O_DIRECT` значит «эта ФС прямую запись не поддерживает»
/// (так отвечает ядро); любая другая ошибка (нет места, нет прав, файл уже есть) — настоящая и
/// возвращается как есть. Запасной путь пишется в манифест (`FramesWriteMode::Buffered`) и в лог.
pub(crate) fn open_frames_file(path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
    open_frames_file_with(path, open_direct)
}

/// То же с подставляемым прямым открытием: тест проверяет запасной путь на любой файловой системе.
fn open_frames_file_with(
    path: &Path,
    open_direct_file: impl FnOnce(&Path) -> Result<File, DirectOpenError>,
) -> io::Result<Box<dyn DurableWrite + Send>> {
    match open_direct_file(path) {
        Ok(file) => Ok(Box::new(DirectFramesFile { file })),
        Err(DirectOpenError::Unsupported(reason)) => {
            tracing::warn!(%reason, path = %path.display(), "рекордер сцены: прямая запись недоступна, frames.bin пишется через кэш ядра");
            // Ядро могло создать файл до отказа по `O_DIRECT`: создаём/берём тот же путь без `create_new`.
            // Файл новый и пустой (сцена только что создана, `create_new` прямого открытия проверил отсутствие).
            let file = OpenOptions::new().write(true).create(true).truncate(true).open(path)?;
            Ok(Box::new(BufferedFramesFile { file, reason }))
        }
        Err(DirectOpenError::Io(error)) => Err(error),
    }
}

/// Почему не вышло открыть файл прямым путём.
enum DirectOpenError {
    /// Платформа или файловая система не принимает `O_DIRECT` (текст — для манифеста и лога).
    Unsupported(String),
    /// Любая другая ошибка открытия.
    Io(io::Error),
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn open_direct(path: &Path) -> Result<File, DirectOpenError> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::EINVAL) {
                DirectOpenError::Unsupported(format!("файловая система отвергла O_DIRECT при открытии: {error}"))
            } else {
                DirectOpenError::Io(error)
            }
        })
}

/// Вне Linux/Android `O_DIRECT` нет (или иной смысл): остаётся обычная запись.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn open_direct(_path: &Path) -> Result<File, DirectOpenError> {
    Err(DirectOpenError::Unsupported(
        "O_DIRECT не поддерживается на этой платформе".to_owned(),
    ))
}

/// файл кадров, открытый с `O_DIRECT`: писатель сцены обязан присылать записи, кратные блоку.
#[derive(Debug)]
struct DirectFramesFile {
    file: File,
}

impl Write for DirectFramesFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self
            .file
            .write(bytes)
            .map_err(|error| explain_misaligned_write(error, bytes))?;
        reject_unaligned_short_write(written, bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // Файл не буферизует: данные уже у ядра (мимо кэша); долговечность — `sync_to_storage`.
        self.file.flush()
    }
}

/// Короткая запись `O_DIRECT`, не кратная блоку, фатальна: `write_all` продолжит с хвоста, чей размер/смещение
/// уже не выровнены, и ядро ответит `EINVAL`, которое мы бы назвали «дефектом выравнивания» вместо правды
/// (ядро записало меньше, чем просили, — обычно кончается место или прервано устройство).
/// Короткая запись, кратная блоку, безопасна: остаток остаётся выровненным, `write_all` допишет его сам.
/// Настоящая `ENOSPC` приходит ошибкой самого `write` и проходит мимо этой проверки (остаётся «нет места»).
fn reject_unaligned_short_write(written: usize, requested: usize) -> io::Result<usize> {
    let block = DIRECT_IO_BLOCK_BYTES.get();
    if written < requested && !written.is_multiple_of(block) {
        return Err(io::Error::other(format!(
            "короткая запись O_DIRECT: ядро приняло {written} байт из {requested} (не кратно блоку {block}), \
             продолжить выровненно нельзя"
        )));
    }
    Ok(written)
}

/// `EINVAL` на самой записи при `O_DIRECT` — нарушено выравнивание: это дефект кода (писатель обязан
/// соблюдать кратность), а не повод молча переключиться на запись через кэш. Даём понятный текст.
fn explain_misaligned_write(error: io::Error, bytes: &[u8]) -> io::Error {
    if error.raw_os_error() != Some(libc_einval()) {
        return error;
    }
    let block = DIRECT_IO_BLOCK_BYTES.get();
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "ядро отвергло запись O_DIRECT (EINVAL): нарушено выравнивание — длина {} Б (остаток от блока {block}: {}), \
             адрес буфера (остаток {}); это дефект писателя сцены",
            bytes.len(),
            bytes.len() % block,
            bytes.as_ptr() as usize % block
        ),
    )
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn libc_einval() -> i32 {
    libc::EINVAL
}

/// Вне Linux/Android прямой файл не создаётся, ветка нужна лишь для сборки.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn libc_einval() -> i32 {
    22
}

impl DurableWrite for DirectFramesFile {
    /// Метаданные (размер файла, размещение) всё равно требуют `fsync`: прямая запись их не сбрасывает.
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn alignment(&self) -> WriteAlignment {
        WriteAlignment::Block(DIRECT_IO_BLOCK_BYTES)
    }

    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::Direct
    }
}

/// Запасной файл кадров: обычный файл через кэш ядра, причина отказа от прямого пути — в манифесте.
#[derive(Debug)]
struct BufferedFramesFile {
    file: File,
    reason: String,
}

impl Write for BufferedFramesFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl DurableWrite for BufferedFramesFile {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::buffered(format!("запасной путь: {}", self.reason))
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn einval_on_write_becomes_an_explained_alignment_defect() {
        let error = explain_misaligned_write(io::Error::from_raw_os_error(libc::EINVAL), &[0u8; 100]);
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let text = error.to_string();
        assert!(text.contains("O_DIRECT") && text.contains("выравнивание"), "{text}");
        assert!(text.contains("100"), "в тексте длина записи: {text}");
    }

    #[test]
    fn unaligned_short_write_is_an_explicit_error_not_a_later_alignment_defect() {
        let error = reject_unaligned_short_write(5000, 8192).expect_err("короткая невыровненная запись");
        let text = error.to_string();
        assert!(
            text.contains("короткая запись") && text.contains("5000") && text.contains("8192"),
            "{text}"
        );
        assert!(!text.contains("выравнивание: "), "это не дефект выравнивания: {text}");
    }

    #[test]
    fn block_multiple_short_write_and_full_write_pass_through_for_write_all_to_continue() {
        assert_eq!(reject_unaligned_short_write(4096, 8192).expect("кратная блоку"), 4096);
        assert_eq!(reject_unaligned_short_write(8192, 8192).expect("полная"), 8192);
        assert_eq!(reject_unaligned_short_write(0, 0).expect("пустая"), 0);
    }

    #[test]
    fn other_write_errors_pass_through_untouched_so_out_of_space_stays_recognizable() {
        let error = explain_misaligned_write(io::Error::from_raw_os_error(libc::ENOSPC), &[0u8; 4096]);
        assert_eq!(error.raw_os_error(), Some(libc::ENOSPC));
    }

    #[test]
    fn frames_file_in_a_fresh_directory_opens_in_one_of_the_two_modes_and_refuses_an_existing_file() {
        let directory = std::env::temp_dir().join(format!("frames-file-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("каталог теста");
        let path = directory.join("frames.bin");
        let sink = open_frames_file(&path).expect("открыть");
        match sink.write_mode() {
            FramesWriteMode::Direct => assert_eq!(sink.alignment(), WriteAlignment::Block(DIRECT_IO_BLOCK_BYTES)),
            FramesWriteMode::Buffered { reason } => {
                assert!(reason.contains("запасной путь"), "{reason}");
                assert_eq!(
                    sink.alignment(),
                    WriteAlignment::Unaligned,
                    "запасной путь пишет без выравнивания"
                );
            }
        }
        let second = open_frames_file(&path).err().expect("файл уже есть: не затирать");
        assert_eq!(second.kind(), io::ErrorKind::AlreadyExists);
        drop(sink);
        std::fs::remove_dir_all(&directory).expect("убрать каталог теста");
    }

    /// Файловая система создала файл и только потом отвергла `O_DIRECT` (так бывает): запасной путь
    /// обязан взять уже созданный файл, а не упасть на «файл существует».
    #[test]
    fn fallback_takes_the_file_created_before_the_direct_open_was_rejected() {
        let directory = std::env::temp_dir().join(format!("frames-file-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("каталог теста");
        let path = directory.join("frames.bin");
        let mut sink = open_frames_file_with(&path, |created_path| {
            File::create_new(created_path).expect("ФС успела создать файл");
            Err(DirectOpenError::Unsupported("подставной отказ ФС".to_owned()))
        })
        .expect("запасной путь открывается");

        assert_eq!(sink.alignment(), WriteAlignment::Unaligned);
        let FramesWriteMode::Buffered { reason } = sink.write_mode() else {
            panic!("ждали запасной режим");
        };
        assert!(
            reason.contains("запасной путь") && reason.contains("подставной отказ ФС"),
            "{reason}"
        );
        sink.write_all(&[5u8; 100]).expect("запись в запасной файл");
        sink.sync_to_storage().expect("сброс");
        assert_eq!(std::fs::read(&path).expect("файл"), vec![5u8; 100]);
        std::fs::remove_dir_all(&directory).expect("убрать каталог теста");
    }

    #[test]
    fn non_einval_open_failure_is_returned_not_hidden_by_the_fallback() {
        let directory = std::env::temp_dir().join(format!("frames-file-nospace-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("каталог теста");
        let path = directory.join("frames.bin");
        let error = open_frames_file_with(&path, |_| {
            Err(DirectOpenError::Io(io::Error::from(io::ErrorKind::StorageFull)))
        })
        .err()
        .expect("настоящая ошибка не маскируется");
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(!path.exists(), "запасной путь не создавал файл");
        std::fs::remove_dir_all(&directory).expect("убрать каталог теста");
    }
}
