//! Нейтральный кодек сообщений SAF-пикера и проверки каталогов (`SafStorageBridge` ↔ Rust).

use serde::Deserialize;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickOutcome, SafPickRequestId, SafPickResult, SafRejectionCause,
};
use thiserror::Error;

/// Коды исхода `ShellBridge.nativeSafDirectoryPicked` (контракт с `SafStorageBridge.kt`).
pub const OUTCOME_SELECTED: i32 = 1;
pub const OUTCOME_CANCELLED: i32 = 2;
pub const OUTCOME_UNAVAILABLE: i32 = 3;
/// Каталог отвергнут: ждали съёмный USB OTG, а том несъёмный.
pub const OUTCOME_REJECTED_NOT_REMOVABLE_USB: i32 = 4;
/// Каталог отвергнут: его том не подключён или не смонтирован.
pub const OUTCOME_REJECTED_VOLUME_NOT_MOUNTED: i32 = 5;
/// Каталог отвергнут: не каталог, нельзя создавать файлы или нет прав.
pub const OUTCOME_REJECTED_NOT_WRITABLE: i32 = 6;
/// Каталог отвергнут: проверка не удалась (ошибка провайдера, место не определилось, право не взято).
pub const OUTCOME_REJECTED_PROBE_FAILED: i32 = 7;

/// Номер запроса, которым Kotlin помечает ответ пикера без открытого запроса (`SafStorageBridge.ORPHAN_REQUEST_ID`):
/// например, процесс пересоздан, пока пикер был открыт. Брокер номеров с нуля не выдаёт, поэтому такой ответ
/// гарантированно посчитается устаревшим, а не применится к чужому запросу.
pub const ORPHAN_REQUEST_ID: i64 = 0;

/// Ошибка разбора JNI-колбэка выбора SAF-папки.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SafWireError {
    #[error("неизвестный код исхода SAF-пикера: {0}")]
    UnknownOutcome(i32),
    #[error("для выбранного SAF-каталога отсутствует tree_uri")]
    MissingTreeUri,
}

/// Разбирает аргументы `ShellBridge.nativeSafDirectoryPicked` в [`SafPickResult`].
///
/// Причина отказа приходит кодом исхода (`OUTCOME_REJECTED_*`), а не текстом: проза платформы (параметр `error`
/// колбэка) в контракт не попадает — её пишет в журнал JNI-колбэк оболочки.
pub fn decode_saf_pick_result(
    id: i64,
    outcome_code: i32,
    tree_uri: Option<String>,
    label: Option<String>,
    is_removable_usb: bool,
) -> Result<SafPickResult, SafWireError> {
    let request_id = SafPickRequestId(id as u64);
    let outcome = match outcome_code {
        OUTCOME_SELECTED => {
            let uri = tree_uri
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or(SafWireError::MissingTreeUri)?;
            SafPickOutcome::Selected {
                tree_uri: uri,
                label: label.unwrap_or_default(),
                is_removable_usb,
            }
        }
        OUTCOME_CANCELLED => SafPickOutcome::Cancelled,
        OUTCOME_UNAVAILABLE => SafPickOutcome::Unavailable,
        OUTCOME_REJECTED_NOT_REMOVABLE_USB => rejected(SafRejectionCause::NotRemovableUsb),
        OUTCOME_REJECTED_VOLUME_NOT_MOUNTED => rejected(SafRejectionCause::VolumeNotMounted),
        OUTCOME_REJECTED_NOT_WRITABLE => rejected(SafRejectionCause::NotWritable),
        OUTCOME_REJECTED_PROBE_FAILED => rejected(SafRejectionCause::ProbeFailed),
        other => return Err(SafWireError::UnknownOutcome(other)),
    };
    Ok(SafPickResult {
        id: request_id,
        outcome,
    })
}

fn rejected(cause: SafRejectionCause) -> SafPickOutcome {
    SafPickOutcome::Rejected { cause }
}

/// Как [`decode_saf_pick_result`], но запрос не теряется никогда: испорченный ответ платформы превращается в
/// [`SafPickOutcome::Unavailable`] того же номера (ошибка разбора возвращается рядом для счётчика сбоев).
///
/// Иначе открытый запрос брокера ждал бы ответа вечно, а новый пикер не открылся бы до перезапуска.
///
/// Права на каталог этот путь не освобождает, и это намеренно: разбор падает только на неизвестном коде исхода или на
/// «выбрано» без адреса. В первом случае Kotlin постоянное право не брал (оно берётся только в ветке «выбрано», после
/// проверки каталога), во втором отпускать нечего — адреса нет.
pub fn decode_saf_pick_result_or_unavailable(
    id: i64,
    outcome_code: i32,
    tree_uri: Option<String>,
    label: Option<String>,
    is_removable_usb: bool,
) -> (SafPickResult, Option<SafWireError>) {
    match decode_saf_pick_result(id, outcome_code, tree_uri, label, is_removable_usb) {
        Ok(result) => (result, None),
        Err(wire_error) => {
            let result = SafPickResult {
                id: SafPickRequestId(id as u64),
                outcome: SafPickOutcome::Unavailable,
            };
            (result, Some(wire_error))
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawSafProbe {
    status: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    is_removable_usb: bool,
    #[serde(default)]
    free_bytes: u64,
    #[serde(default)]
    total_bytes: u64,
    reason: Option<String>,
}

/// Разбирает JSON ответа `SafStorageBridge.inspectDirectoryTreeJson`.
pub fn parse_saf_directory_probe(json: &str) -> SafDirectoryProbe {
    let raw: RawSafProbe = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(err) => {
            return SafDirectoryProbe::Unavailable {
                reason: format!("неверный JSON проверки SAF: {err}"),
            };
        }
    };
    let reason = raw.reason.unwrap_or_default();
    match raw.status.as_str() {
        "ready" => SafDirectoryProbe::Ready {
            label: raw.label,
            is_removable_usb: raw.is_removable_usb,
            free_bytes: raw.free_bytes,
            total_bytes: raw.total_bytes,
        },
        "volume_disconnected" => SafDirectoryProbe::VolumeDisconnected {
            reason: if reason.is_empty() {
                "внешний накопитель USB OTG отключён".to_owned()
            } else {
                reason
            },
        },
        "permission_missing" => SafDirectoryProbe::PermissionMissing,
        "not_directory" => SafDirectoryProbe::NotDirectory { reason },
        _ => SafDirectoryProbe::Unavailable {
            reason: if reason.is_empty() {
                format!("неизвестный статус SAF: {}", raw.status)
            } else {
                reason
            },
        },
    }
}

#[derive(Debug, Deserialize)]
struct RawPersistedTree {
    tree_uri: String,
    can_read: bool,
    can_write: bool,
}

/// Разбирает JSON ответа `SafStorageBridge.listPersistedTreesJson`.
pub fn parse_persisted_saf_trees(json: &str) -> Vec<PersistedSafTree> {
    serde_json::from_str::<Vec<RawPersistedTree>>(json)
        .unwrap_or_default()
        .into_iter()
        .map(|raw| PersistedSafTree {
            tree_uri: raw.tree_uri,
            can_read: raw.can_read,
            can_write: raw.can_write,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_pick_outcomes_and_rejects_invalid_cases() {
        let selected = decode_saf_pick_result(
            7,
            OUTCOME_SELECTED,
            Some("content://com.android.externalstorage.documents/tree/4E21-0000%3A".to_owned()),
            Some("USB Drive".to_owned()),
            true,
        )
        .expect("selected");
        assert_eq!(selected.id, SafPickRequestId(7));
        assert_eq!(
            selected.outcome,
            SafPickOutcome::Selected {
                tree_uri: "content://com.android.externalstorage.documents/tree/4E21-0000%3A".to_owned(),
                label: "USB Drive".to_owned(),
                is_removable_usb: true,
            }
        );

        let cancelled = decode_saf_pick_result(8, OUTCOME_CANCELLED, None, None, false).expect("cancelled");
        assert_eq!(cancelled.outcome, SafPickOutcome::Cancelled);

        let unavailable = decode_saf_pick_result(9, OUTCOME_UNAVAILABLE, None, None, false).expect("unavailable");
        assert_eq!(unavailable.outcome, SafPickOutcome::Unavailable);

        assert_eq!(
            decode_saf_pick_result(10, OUTCOME_SELECTED, None, None, false),
            Err(SafWireError::MissingTreeUri)
        );
        assert_eq!(
            decode_saf_pick_result(11, 99, None, None, false),
            Err(SafWireError::UnknownOutcome(99))
        );
    }

    #[test]
    fn broken_platform_answer_still_closes_the_request_as_unavailable() {
        let (result, wire_error) =
            decode_saf_pick_result_or_unavailable(12, OUTCOME_SELECTED, Some("   ".to_owned()), None, false);
        assert_eq!(result.id, SafPickRequestId(12));
        assert_eq!(result.outcome, SafPickOutcome::Unavailable);
        assert_eq!(wire_error, Some(SafWireError::MissingTreeUri));

        let (result, wire_error) = decode_saf_pick_result_or_unavailable(13, 77, None, None, false);
        assert_eq!(result.id, SafPickRequestId(13));
        assert_eq!(result.outcome, SafPickOutcome::Unavailable);
        assert_eq!(wire_error, Some(SafWireError::UnknownOutcome(77)));

        let (result, wire_error) = decode_saf_pick_result_or_unavailable(14, OUTCOME_CANCELLED, None, None, false);
        assert_eq!(result.outcome, SafPickOutcome::Cancelled);
        assert_eq!(wire_error, None);
    }

    #[test]
    fn each_rejection_code_decodes_to_its_typed_cause_without_platform_prose() {
        let cases = [
            (OUTCOME_REJECTED_NOT_REMOVABLE_USB, SafRejectionCause::NotRemovableUsb),
            (OUTCOME_REJECTED_VOLUME_NOT_MOUNTED, SafRejectionCause::VolumeNotMounted),
            (OUTCOME_REJECTED_NOT_WRITABLE, SafRejectionCause::NotWritable),
            (OUTCOME_REJECTED_PROBE_FAILED, SafRejectionCause::ProbeFailed),
        ];
        for (code, cause) in cases {
            let result = decode_saf_pick_result(21, code, None, None, false).expect("отказ разобран");
            assert_eq!(result.id, SafPickRequestId(21));
            assert_eq!(result.outcome, SafPickOutcome::Rejected { cause }, "код {code}");
        }
    }

    #[test]
    fn orphan_answer_keeps_reserved_id_zero() {
        let (result, _) =
            decode_saf_pick_result_or_unavailable(ORPHAN_REQUEST_ID, OUTCOME_CANCELLED, None, None, false);
        assert_eq!(result.id, SafPickRequestId(0));
    }

    #[test]
    fn parses_directory_probe_and_persisted_trees() {
        let ready = parse_saf_directory_probe(
            r#"{"status":"ready","label":"Lexar USB","is_removable_usb":true,"free_bytes":64000000000,"total_bytes":128000000000,"reason":null}"#,
        );
        assert_eq!(
            ready,
            SafDirectoryProbe::Ready {
                label: "Lexar USB".to_owned(),
                is_removable_usb: true,
                free_bytes: 64_000_000_000,
                total_bytes: 128_000_000_000,
            }
        );

        let disc = parse_saf_directory_probe(
            r#"{"status":"volume_disconnected","label":"","is_removable_usb":true,"free_bytes":0,"total_bytes":0,"reason":"том USB не найден"}"#,
        );
        assert_eq!(
            disc,
            SafDirectoryProbe::VolumeDisconnected {
                reason: "том USB не найден".to_owned()
            }
        );

        let missing = parse_saf_directory_probe(r#"{"status":"permission_missing"}"#);
        assert_eq!(missing, SafDirectoryProbe::PermissionMissing);

        let persisted =
            parse_persisted_saf_trees(r#"[{"tree_uri":"content://tree/1","can_read":true,"can_write":true}]"#);
        assert_eq!(
            persisted,
            vec![PersistedSafTree {
                tree_uri: "content://tree/1".to_owned(),
                can_read: true,
                can_write: true,
            }]
        );
    }
}
