//! Контракт выбора и проверки SAF-папок и внешнего USB OTG накопителя на шве Android ↔ Rust (`VD15`).

use serde::Serialize;

use crate::commands::CommandOutcome;

/// Идентификатор асинхронного запроса системного пикера SAF (`ACTION_OPEN_DOCUMENT_TREE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct SafPickRequestId(pub u64);

/// Запрос на выбор произвольной папки или USB OTG через системный SAF-пикер.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SafPickRequest {
    pub id: SafPickRequestId,
    /// Начальный каталог, если нужно открыть пикер рядом с уже выбранным.
    pub initial_tree_uri: Option<String>,
}

/// Итог выбора папки в SAF-пикере.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SafPickOutcome {
    /// Пользователь выбрал папку и приложение получило `persistableUriPermission`.
    Selected {
        tree_uri: String,
        label: String,
        is_removable_usb: bool,
    },
    /// Пользователь закрыл пикер без выбора.
    Cancelled,
    /// Каталог выбран, но платформа его не приняла: постоянное право не взято. Причина — типом, чтобы экран сказал
    /// своими словами из таблицы текстов; прозу платформы оболочка пишет только в журнал.
    Rejected { cause: SafRejectionCause },
    /// Пикер не открылся (уже открыт другой, нет приложения выбора) или его ответ потерян / испорчен по дороге.
    /// Подробности — только в журнале оболочки.
    Unavailable,
}

/// Почему выбранный в пикере каталог не принят местом записи (`VD15`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SafRejectionCause {
    /// Ждали съёмный USB OTG, а каталог лежит на несъёмном томе (внутренняя память).
    NotRemovableUsb,
    /// Том каталога не подключён или не смонтирован.
    VolumeNotMounted,
    /// Каталог не годится для записи: это не каталог, в нём нельзя создавать файлы или нет прав.
    NotWritable,
    /// Проверка каталога не удалась (ошибка провайдера документов, не определилось свободное место, права не взяты).
    ProbeFailed,
}

/// Событие-ответ от платформы на [`SafPickRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SafPickResult {
    pub id: SafPickRequestId,
    pub outcome: SafPickOutcome,
}

/// Ожидает ли проверка съёмного USB-накопителя или допускает любую SAF-папку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SafVolumeExpectation {
    /// Обычная SAF-папка (внутренняя память, SD-карта или внешний том).
    AnyDirectory,
    /// Строго внешний съёмный том USB OTG.
    RemovableUsb,
}

/// Результат проверки доступности и остатка свободного места выбранной SAF-папки / USB OTG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SafDirectoryProbe {
    /// Том смонтирован, права на запись есть, место определено.
    Ready {
        label: String,
        is_removable_usb: bool,
        free_bytes: u64,
        total_bytes: u64,
    },
    /// Съёмный USB-том отключён или вставлен другой носитель с иным UUID.
    VolumeDisconnected { reason: String },
    /// Потеряно постоянное разрешение SAF (`persistableUriPermission`).
    PermissionMissing,
    /// Выбранный URI больше не является каталогом или не поддерживает создание файлов.
    NotDirectory { reason: String },
    /// Иная ошибка проверки хранилища.
    Unavailable { reason: String },
}

/// Условия, на которых платформа принимает выбранный в пикере каталог (`VD15`).
///
/// Платформа проверяет каталог **до** того, как сделает разрешение постоянным: отклонённый каталог не оставляет
/// за собой `persistableUriPermission`. Уборкой постоянных прав платформа больше не занимается: какой каталог перестал
/// быть местом записи, знает только Rust (экран настроек), и он сам просит отпустить право точечно —
/// [`SafStorageService::release_persisted_grant`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SafPickAcceptance {
    /// Какой том годится: любая папка или строго съёмный USB OTG.
    pub volume: SafVolumeExpectation,
}

impl SafPickAcceptance {
    /// Любая папка (диагностические сценарии, тесты и платформы без проверки до разрешения).
    pub fn any_directory() -> Self {
        Self {
            volume: SafVolumeExpectation::AnyDirectory,
        }
    }
}

/// Запись о сохранённом Android `persistableUriPermission` для автоподхвата флешки (`A2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersistedSafTree {
    pub tree_uri: String,
    pub can_read: bool,
    pub can_write: bool,
}

/// Сервис SAF-хранилища и USB OTG на шве Android ↔ Rust.
pub trait SafStorageService: Send + Sync {
    /// Открывает системный пикер `ACTION_OPEN_DOCUMENT_TREE`; ответ приходит событием [`ShellEvent::SafDirectoryPicked`].
    fn request_directory_tree(&self, request: &SafPickRequest) -> CommandOutcome;

    /// Открывает пикер с условиями приёма каталога ([`SafPickAcceptance`]): проверка до постоянного разрешения,
    /// отказ съёмному тому не того типа.
    ///
    /// По умолчанию (фейки и платформы без проверки до разрешения) условия не применяются и пикер открывается как
    /// [`Self::request_directory_tree`]; Android переопределяет метод и исполняет условия в `SafStorageBridge.kt`.
    fn request_directory_tree_accepting(
        &self,
        request: &SafPickRequest,
        acceptance: &SafPickAcceptance,
    ) -> CommandOutcome {
        let _conditions_not_enforced_by_this_platform = acceptance;
        self.request_directory_tree(request)
    }

    /// Синхронная проверка доступности сохранённого `tree_uri` и свободного места (без создания временных файлов).
    fn inspect_directory_tree(&self, tree_uri: &str, expectation: SafVolumeExpectation) -> SafDirectoryProbe;

    /// Список постоянных SAF-доступов, выданных пользователем ранее.
    fn list_persisted_trees(&self) -> Vec<PersistedSafTree>;

    /// Отпускает постоянное право (`releasePersistableUriPermission`) РОВНО на каталог `tree_uri`.
    ///
    /// Обязательный метод: у каталога, переставшего быть местом записи (или выбранного и не принятого), право иначе
    /// копилось бы к системному пределу числа разрешений. Команда неблокирующая (ставится в очередь платформы, как
    /// прочие): [`CommandOutcome::Queued`] — принята; [`CommandOutcome::NotAttached`] / [`CommandOutcome::Backpressure`]
    /// — не принята, и вызывающий решает, повторять ли. Какой каталог ещё нужен, платформа не знает: защиту «не
    /// отпускать рабочее место записи» держит вызывающий (экран).
    fn release_persisted_grant(&self, tree_uri: &str) -> CommandOutcome;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Платформа-фейк: помнит, что у неё просили, и отвечает заданным итогом постановки.
    struct RecordingPlatform {
        release_outcome: CommandOutcome,
        picks: Mutex<Vec<SafPickRequestId>>,
        released: Mutex<Vec<String>>,
    }

    impl RecordingPlatform {
        fn answering(release_outcome: CommandOutcome) -> Self {
            Self {
                release_outcome,
                picks: Mutex::default(),
                released: Mutex::default(),
            }
        }
    }

    impl SafStorageService for RecordingPlatform {
        fn request_directory_tree(&self, request: &SafPickRequest) -> CommandOutcome {
            self.picks.lock().unwrap().push(request.id);
            CommandOutcome::Queued
        }

        fn inspect_directory_tree(&self, _tree_uri: &str, _expectation: SafVolumeExpectation) -> SafDirectoryProbe {
            SafDirectoryProbe::PermissionMissing
        }

        fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
            Vec::new()
        }

        fn release_persisted_grant(&self, tree_uri: &str) -> CommandOutcome {
            if self.release_outcome == CommandOutcome::Queued {
                self.released.lock().unwrap().push(tree_uri.to_owned());
            }
            self.release_outcome
        }
    }

    #[test]
    fn release_reports_each_outcome_and_touches_only_the_named_tree() {
        for outcome in [
            CommandOutcome::Queued,
            CommandOutcome::NotAttached,
            CommandOutcome::Backpressure,
        ] {
            let platform = RecordingPlatform::answering(outcome);
            assert_eq!(platform.release_persisted_grant("content://tree/old"), outcome);
            let expected: Vec<String> = if outcome == CommandOutcome::Queued {
                vec!["content://tree/old".to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(*platform.released.lock().unwrap(), expected, "{outcome:?}");
            // Отпускание права не открывает пикер: чужое состояние не тронуто.
            assert!(platform.picks.lock().unwrap().is_empty(), "{outcome:?}");
        }
    }

    #[test]
    fn default_accepting_request_forwards_to_the_plain_request_for_platforms_without_checks() {
        let platform = RecordingPlatform::answering(CommandOutcome::Queued);
        let request = SafPickRequest {
            id: SafPickRequestId(5),
            initial_tree_uri: None,
        };

        let outcome = platform.request_directory_tree_accepting(
            &request,
            &SafPickAcceptance {
                volume: SafVolumeExpectation::RemovableUsb,
            },
        );

        assert_eq!(outcome, CommandOutcome::Queued);
        assert_eq!(*platform.picks.lock().unwrap(), vec![SafPickRequestId(5)]);
    }

    #[test]
    fn any_directory_acceptance_expects_no_particular_volume() {
        assert_eq!(
            SafPickAcceptance::any_directory().volume,
            SafVolumeExpectation::AnyDirectory
        );
    }
}
