//! Порт «полка сцен»: что лежит, как открыть файл, как удалить.
//!
//! `lan-share` не знает ни путей, ни форматов: полку ему даёт приложение (`SceneCatalog`).
//! Именно полка решает, что сцена пишется, что она оборвана, что удалять нельзя, и проверяет
//! имена по своим правилам; сервер лишь раздаёт ответы и переводит ошибки полки в коды протокола.

use std::fs::File;
use std::io;

/// Готова ли полка отдавать содержимое файлов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShelfReadiness {
    /// Можно отдавать.
    Ready,
    /// Идёт съёмка RAW-сцены: тела файлов ждут, съёмка главнее раздачи.
    WaitingForRecording,
}

/// Состояние сцены на полке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShelfSceneState {
    /// Сцена закрыта и читается.
    Closed,
    /// Сцена оборвана (приложение закрыли посреди записи) или нечитаема.
    Unfinished,
    /// Сцена пишется прямо сейчас.
    Recording,
}

/// Файл сцены в списке.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShelfFileEntry {
    /// Имя файла внутри сцены.
    pub name: String,
    /// Размер в байтах.
    pub bytes: u64,
}

/// Сцена в списке.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShelfScene {
    /// Имя сцены (например, `20261219T064114Z`).
    pub id: String,
    /// Состояние.
    pub state: ShelfSceneState,
    /// Файлы; у пишущейся сцены список пустой.
    pub files: Vec<ShelfFileEntry>,
}

/// Открытый для чтения файл сцены.
#[derive(Debug)]
pub struct ShelfFile {
    /// Открытый файл.
    pub file: File,
    /// Размер, который полка объявляет клиенту (отдаётся ровно столько).
    pub bytes: u64,
}

/// Результат удаления сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovedScene {
    /// Сколько байт освобождено.
    pub bytes: u64,
}

/// Сбой накопителя при чтении списка.
#[derive(Debug, thiserror::Error)]
pub enum ShelfError {
    /// Сбой накопителя.
    #[error("сбой накопителя: {0}")]
    Storage(#[source] io::Error),
}

/// Почему файл не открылся.
#[derive(Debug, thiserror::Error)]
pub enum OpenFileError {
    /// Имя сцены или файла недопустимо по правилам полки.
    #[error("недопустимое имя")]
    InvalidName,
    /// Нет такой сцены.
    #[error("нет такой сцены")]
    SceneAbsent,
    /// В сцене нет такого файла.
    #[error("в сцене нет такого файла")]
    FileAbsent,
    /// Сцена пишется прямо сейчас.
    #[error("сцена пишется сейчас")]
    Recording,
    /// Сцена уже удаляется.
    #[error("сцена уже удаляется")]
    BeingRemoved,
    /// Сбой накопителя.
    #[error("сбой накопителя: {0}")]
    Storage(#[source] io::Error),
}

/// Почему сцена не удалилась.
#[derive(Debug, thiserror::Error)]
pub enum RemoveSceneError {
    /// Имя сцены недопустимо по правилам полки.
    #[error("недопустимое имя")]
    InvalidName,
    /// Нет такой сцены.
    #[error("нет такой сцены")]
    Absent,
    /// Сцена пишется прямо сейчас.
    #[error("сцена пишется сейчас")]
    Recording,
    /// Сцена не закрыта (оборвана): по сети её не удаляют.
    #[error("сцена не закрыта")]
    Unfinished,
    /// Сцена уже удаляется.
    #[error("сцена уже удаляется")]
    BeingRemoved,
    /// Сбой накопителя.
    #[error("сбой накопителя: {0}")]
    Storage(#[source] io::Error),
}

/// Полка сцен. Реализует приложение; вызывается из потоков соединений, поэтому `Send + Sync`.
pub trait SceneShelf: Send + Sync {
    /// Все сцены. Пишущаяся сцена в списке есть, но без файлов.
    fn scenes(&self) -> Result<Vec<ShelfScene>, ShelfError>;
    /// Открывает файл сцены для чтения.
    fn open_file(&self, scene: &str, file: &str) -> Result<ShelfFile, OpenFileError>;
    /// Удаляет сцену. Пишущуюся, оборванную и нечитаемую сцену полка не удаляет никогда.
    fn remove_scene(&self, scene: &str) -> Result<RemovedScene, RemoveSceneError>;
    /// Можно ли сейчас отдавать содержимое файлов. Дёшево: зовётся между шагами отправки.
    fn readiness(&self) -> ShelfReadiness;
}
