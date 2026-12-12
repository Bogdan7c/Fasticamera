//! Типизированная причина, по которой [`super::ProductVideoRecorder`] не начал запись.
//!
//! Раньше старт возвращал `String`, и экран не мог отличить «нет USB» от «нет места» или «упал кодер» — баннер
//! был один на всё. Теперь причина — перечисление; строковый вариант старта остаётся тонкой обёрткой для
//! сценариев (`Display`).

use thiserror::Error;
use video_output::{CoordinatorError, StartRejected, StoragePortError, VideoEncoderPortError};

/// Почему запись не началась.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VideoStartFailure {
    /// USB OTG накопитель отключён или не отвечает.
    #[error("USB OTG накопитель недоступен: {reason}")]
    UsbStorageMissing { reason: String },
    /// Выбранная SAF-папка недоступна.
    #[error("папка сохранения недоступна: {reason}")]
    FolderUnavailable { reason: String },
    /// Свободного места не больше порога автостопа.
    #[error("недостаточно свободного места для старта записи (≤ порога резерва)")]
    StorageFull,
    /// Платформа не сообщила свободное место.
    #[error("не удалось проверить носитель: {reason}")]
    StorageCheckFailed { reason: String },
    /// Координатор ещё не в покое (идёт или финализируется прежняя запись).
    #[error("рекордер занят: прежняя запись ещё не завершена")]
    NotIdle,
    /// Кодер или муксер не открылся.
    #[error("кодер не запустился: {detail}")]
    EncoderFailed { detail: String },
    /// Поток рендера не принял поверхность кодера.
    #[error("видеоцепочка рендера не приняла кодер: {detail}")]
    PreviewChainRejected { detail: String },
    /// Превью видео не взведено: перенастраивать камеру на нажатии нельзя (решение владельца D1).
    #[error("превью видео не взведено")]
    PreviewNotArmed,
    /// Взведённое превью не совпадает с форматом кодера (размер, цвет, частота).
    #[error("взведённое превью не совпадает с кодером: {detail}")]
    PreviewSpecMismatch { detail: String },
    /// Взвод разовой записи (QuickTake) не удался.
    #[error("взвод видео для разовой записи не удался: {detail}")]
    PreviewArmFailed { detail: String },
}

impl VideoStartFailure {
    /// Метка причины для журнала «чёрный ящик» (`start_failed.reason`): `snake_case`, значения стабильны, их читает
    /// инструмент на ПК. Без подробностей (`reason`/`detail` — строки): метка — `&'static str`, запись не аллоцирует.
    pub fn journal_label(&self) -> &'static str {
        match self {
            Self::UsbStorageMissing { .. } => "usb_storage_missing",
            Self::FolderUnavailable { .. } => "folder_unavailable",
            Self::StorageFull => "storage_full",
            Self::StorageCheckFailed { .. } => "storage_check_failed",
            Self::NotIdle => "not_idle",
            Self::EncoderFailed { .. } => "encoder_failed",
            Self::PreviewChainRejected { .. } => "preview_chain_rejected",
            Self::PreviewNotArmed => "preview_not_armed",
            Self::PreviewSpecMismatch { .. } => "preview_spec_mismatch",
            Self::PreviewArmFailed { .. } => "preview_arm_failed",
        }
    }

    /// Отказ на этапе проверки носителя ([`video_output::VideoRecordingCoordinator::preflight_start`]).
    pub(crate) fn from_preflight(error: CoordinatorError) -> Self {
        match error {
            CoordinatorError::NotIdle | CoordinatorError::InvalidPhase(_) => Self::NotIdle,
            CoordinatorError::InsufficientStorageSpace
            | CoordinatorError::StartRejected(StartRejected::InsufficientSpace { .. }) => Self::StorageFull,
            CoordinatorError::Storage(StoragePortError::UsbDisconnected) => Self::UsbStorageMissing {
                reason: StoragePortError::UsbDisconnected.to_string(),
            },
            CoordinatorError::StartRejected(StartRejected::ExternalStorageUnavailable { reason }) => {
                Self::UsbStorageMissing { reason }
            }
            CoordinatorError::Storage(StoragePortError::CustomFolderUnavailable { reason })
            | CoordinatorError::StartRejected(StartRejected::CustomFolderUnavailable { reason }) => {
                Self::FolderUnavailable { reason }
            }
            CoordinatorError::Storage(StoragePortError::Unavailable { reason })
            | CoordinatorError::StartRejected(StartRejected::StorageCheckFailed { reason }) => {
                Self::StorageCheckFailed { reason }
            }
            other @ (CoordinatorError::Timeline(_) | CoordinatorError::Encoder(_)) => Self::EncoderFailed {
                detail: other.to_string(),
            },
        }
    }

    /// Отказ при открытии кодера ([`video_output::VideoRecordingCoordinator::start_preflighted`]).
    pub(crate) fn from_encoder_start(error: CoordinatorError) -> Self {
        match error {
            CoordinatorError::Encoder(VideoEncoderPortError::UsbDisconnected) => Self::UsbStorageMissing {
                reason: VideoEncoderPortError::UsbDisconnected.to_string(),
            },
            CoordinatorError::NotIdle | CoordinatorError::InvalidPhase(_) => Self::NotIdle,
            other => Self::EncoderFailed {
                detail: other.to_string(),
            },
        }
    }
}
