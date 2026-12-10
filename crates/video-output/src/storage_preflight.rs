//! Единая проверка носителя перед записью (`VD15`, `A1`): одна функция решает «можно ли писать сюда» и для
//! фоновой проверки в простое (бейдж `USB OFF / NO DIR / FULL`), и для настоящего старта записи.
//!
//! Раньше было две копии логики (`preflight_storage_readonly` и `preflight_start`), и они разошлись: фоновая
//! называла любую ошибку `DCIM` «нет папки» и не знала про порог автостопа (`BelowHardStop`), из-за чего бейдж
//! показывал «готово», а старт отказывал. Теперь обе ветки координатора (`preflight_storage_readonly` — только
//! показ, `preflight_start` — фиксация отказа в фазе `Failed`) зовут [`evaluate_storage`] и различаются лишь тем,
//! что делают с вердиктом.

use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, RecordingSpaceEstimate, ResolvedVideoProfile, SpaceStatus,
    StorageAvailability, StorageDestination,
};

use crate::ports::{StoragePortError, VideoEncoderPort};
use crate::storage::{RecordingSpaceBudget, StoragePreflightReport, audio_bitrate_bps_for};

/// Почему писать на выбранный носитель сейчас нельзя. Одинаково для фоновой проверки и старта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageRefusal {
    /// USB OTG накопитель отключён или не отвечает.
    UsbDriveUnavailable { reason: String },
    /// Выбранная SAF-папка недоступна (нет прав, удалена, не каталог).
    FolderUnavailable { reason: String },
    /// Свободного места не больше порога автостопа (`max(1 ГиБ, 10 с битрейта)`): старт запрещён.
    BelowHardStop { estimate: RecordingSpaceEstimate },
    /// Платформа не смогла сообщить свободное место штатного `DCIM` (`StatFs` упал). У USB и своей папки такой сбой
    /// становится отказом самого носителя.
    CheckFailed { reason: String },
}

/// Разрешение писать: отчёт носителя и бюджет места по текущему битрейту.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageGrant {
    pub report: StoragePreflightReport,
    pub budget: RecordingSpaceBudget,
}

/// Вердикт фоновой проверки: готов (с отчётом, чтобы пересчитать время без нового опроса) или отказ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageVerdict {
    Ready(StoragePreflightReport),
    Refused(StorageRefusal),
}

/// Немутирующий снимок фоновой проверки носителя (`VD15`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePreflightSnapshot {
    pub destination: StorageDestination,
    pub verdict: StorageVerdict,
    /// Оценка остатка времени; есть и у отказа `BelowHardStop` (чтобы показать красное `0m`).
    pub space_estimate: Option<RecordingSpaceEstimate>,
}

impl StoragePreflightSnapshot {
    /// Собирает снимок для показа из итога [`evaluate_storage`].
    pub fn from_evaluation(destination: &StorageDestination, evaluation: Result<StorageGrant, StorageRefusal>) -> Self {
        match evaluation {
            Ok(grant) => Self {
                destination: destination.clone(),
                space_estimate: Some(grant.budget.current_estimate()),
                verdict: StorageVerdict::Ready(grant.report),
            },
            Err(refusal) => Self {
                destination: destination.clone(),
                space_estimate: match &refusal {
                    StorageRefusal::BelowHardStop { estimate } => Some(*estimate),
                    _ => None,
                },
                verdict: StorageVerdict::Refused(refusal),
            },
        }
    }

    /// Доступность носителя в терминах контракта экрана.
    ///
    /// `None` значит «неизвестно»: платформа не ответила о свободном месте штатного `DCIM`. Это НЕ «нет папки»:
    /// старт в `DCIM` тогда решает настоящая проверка при старте.
    pub fn availability(&self) -> Option<StorageAvailability> {
        match &self.verdict {
            StorageVerdict::Ready(report) => Some(StorageAvailability::Ready {
                free_bytes: report.free_bytes,
                total_bytes: report.total_bytes,
                label: report.label.clone(),
                is_removable_usb: report.is_removable_usb,
            }),
            StorageVerdict::Refused(refusal) => refusal_availability(refusal),
        }
    }

    /// Свободное место из последнего успешного опроса (для пересчёта остатка без нового опроса носителя).
    pub fn ready_report(&self) -> Option<&StoragePreflightReport> {
        match &self.verdict {
            StorageVerdict::Ready(report) => Some(report),
            StorageVerdict::Refused(_) => None,
        }
    }
}

/// Бейдж носителя по отказу. Решение «что случилось с носителем» принято один раз, при создании отказа
/// ([`refusal_from_port_error`]); здесь только перевод в термины экрана.
fn refusal_availability(refusal: &StorageRefusal) -> Option<StorageAvailability> {
    match refusal {
        StorageRefusal::UsbDriveUnavailable { reason } => {
            Some(StorageAvailability::ExternalStorageUnavailable { reason: reason.clone() })
        }
        StorageRefusal::FolderUnavailable { reason } => {
            Some(StorageAvailability::CustomFolderUnavailable { reason: reason.clone() })
        }
        StorageRefusal::BelowHardStop { estimate } => Some(StorageAvailability::InsufficientSpace {
            free_bytes: estimate.free_bytes,
            reserve_bytes: estimate.reserve_bytes,
        }),
        // Сюда попадает только штатный `DCIM` (у USB и своей папки сбой опроса уже стал отказом носителя):
        // «неизвестно», а не «нет папки» — старт в `DCIM` решает настоящая проверка.
        StorageRefusal::CheckFailed { .. } => None,
    }
}

/// Бюджет места по свободным байтам, битрейту профиля, звуку и порогу предупреждения.
///
/// Отдельно от опроса носителя: смена битрейта пересчитывает остаток по уже известным свободным байтам.
pub fn space_budget_for(
    free_bytes: u64,
    profile: &ResolvedVideoProfile,
    audio_config: &AudioRecordingConfig,
    warning_threshold: LowSpaceWarningThreshold,
) -> RecordingSpaceBudget {
    let audio_bitrate_bps = audio_bitrate_bps_for(profile.records_audio, audio_config);
    RecordingSpaceBudget::new(
        free_bytes,
        u64::from(profile.bitrate_kbps.as_bps()),
        audio_bitrate_bps,
        warning_threshold,
    )
}

/// Единственное решение «можно ли писать на `destination`» (`VD15` + `A1`).
///
/// Опрашивает порт носителя ровно один раз и применяет одинаковые правила для обоих режимов: ярлыки отказов и
/// порог автостопа `BelowHardStop` совпадают в фоновой проверке и при старте.
pub fn evaluate_storage(
    encoder_port: &dyn VideoEncoderPort,
    profile: &ResolvedVideoProfile,
    destination: &StorageDestination,
    warning_threshold: LowSpaceWarningThreshold,
    audio_config: &AudioRecordingConfig,
) -> Result<StorageGrant, StorageRefusal> {
    let report = encoder_port
        .preflight_storage(destination)
        .map_err(|err| refusal_from_port_error(destination, err))?;
    evaluate_known_free_space(report, profile, warning_threshold, audio_config)
}

/// Правило порога автостопа для уже известного отчёта носителя (без нового опроса).
///
/// Им же пользуется [`evaluate_storage`], поэтому пересчёт остатка при смене битрейта даёт тот же вердикт, что
/// полная проверка с теми же свободными байтами.
pub fn evaluate_known_free_space(
    report: StoragePreflightReport,
    profile: &ResolvedVideoProfile,
    warning_threshold: LowSpaceWarningThreshold,
    audio_config: &AudioRecordingConfig,
) -> Result<StorageGrant, StorageRefusal> {
    let budget = space_budget_for(report.free_bytes, profile, audio_config, warning_threshold);
    let estimate = budget.current_estimate();
    if estimate.status == SpaceStatus::BelowHardStop {
        return Err(StorageRefusal::BelowHardStop { estimate });
    }
    Ok(StorageGrant { report, budget })
}

fn refusal_from_port_error(destination: &StorageDestination, err: StoragePortError) -> StorageRefusal {
    match err {
        StoragePortError::UsbDisconnected => StorageRefusal::UsbDriveUnavailable {
            reason: StoragePortError::UsbDisconnected.to_string(),
        },
        StoragePortError::CustomFolderUnavailable { reason } => match destination {
            // Порт SAF для USB может вернуть «папка недоступна» (не каталог / сбой провайдера): для пользователя
            // это всё равно «USB недоступен».
            StorageDestination::UsbOtgSaf(_) => StorageRefusal::UsbDriveUnavailable { reason },
            StorageDestination::CustomSafFolder(_) | StorageDestination::DefaultMediaStore => {
                StorageRefusal::FolderUnavailable { reason }
            }
        },
        // Сбой опроса места называется по носителю ОДИН раз, здесь: бейдж (`USB OFF / NO DIR`) и баннер старта
        // берут отказ отсюда и поэтому не расходятся. Раньше бейдж решал сам, а старт говорил «проверка не удалась».
        StoragePortError::Unavailable { reason } => match destination {
            StorageDestination::UsbOtgSaf(_) => StorageRefusal::UsbDriveUnavailable { reason },
            StorageDestination::CustomSafFolder(_) => StorageRefusal::FolderUnavailable { reason },
            StorageDestination::DefaultMediaStore => StorageRefusal::CheckFailed { reason },
        },
    }
}

#[cfg(test)]
#[path = "storage_preflight_tests.rs"]
mod tests;
