//! Отказы подготовки сцены. Каждая причина названа отдельно: экран и сценарий показывают человеку, что именно
//! не так, а приложение откатывает старт (журнал закрыт, каталог сцены убран, копия полного ответа выключена).

use raw_series::scene::SceneStream;

use crate::config::SceneRecorderConfigError;

/// Почему сцену подготовить не удалось. До этого момента на накопителе ничего не записано, кроме каталога
/// сцены и (после создания писателя) манифеста со статусом «идёт».
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PrepareRefusal {
    #[error("настройки рекордера сцены неверны: {0}")]
    InvalidConfig(#[from] SceneRecorderConfigError),
    #[error("номер сцены «{scene_id}» не годится для журнала: {message}")]
    InvalidJournalSceneId { scene_id: String, message: String },
    #[error("у сцены нет основного потока кадров")]
    NoMainStream,
    #[error("поток {stream} назван в запросе дважды")]
    DuplicateStream { stream: SceneStream },
    #[error("камера потока {stream} не прислала ни одного кадра за {waited_ms} мс")]
    NoFrameFromCamera { stream: SceneStream, waited_ms: u32 },
    #[error("раскладка буфера потока {stream} не прочитана: {message}")]
    LayoutUnreadable { stream: SceneStream, message: String },
    #[error("свободное место на накопителе не измерено: {message}")]
    FreeSpaceUnknown { message: String },
    /// Места не хватает даже на разгон и минимальную полезную часть.
    #[error(
        "мало места: свободно {free_bytes} Б, под сцену доступно {available_bytes} Б, а нужно хотя бы {needed_bytes} Б \
         (разгон и минимальная полезная часть)"
    )]
    NotEnoughSpace {
        free_bytes: u64,
        available_bytes: u64,
        needed_bytes: u64,
    },
    #[error("описание камеры «{camera}» недоступно: {message}")]
    CameraDescriptionUnavailable { camera: String, message: String },
    #[error("сцена не создана на накопителе: {message}")]
    Storage { message: String },
    #[error("поток рекордера не запущен: {message}")]
    ThreadSpawn { message: String },
}
