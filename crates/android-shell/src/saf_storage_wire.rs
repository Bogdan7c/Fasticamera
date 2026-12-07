//! Нейтральный кодек сообщений SAF-пикера и проверки каталогов (`SafStorageBridge` ↔ Rust).

use serde::Deserialize;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickOutcome, SafPickRequestId, SafPickResult,
};
use thiserror::Error;

/// Коды исхода `ShellBridge.nativeSafDirectoryPicked` (контракт с `SafStorageBridge.kt`).
pub const OUTCOME_SELECTED: i32 = 1;
pub const OUTCOME_CANCELLED: i32 = 2;
pub const OUTCOME_UNAVAILABLE: i32 = 3;

/// Ошибка разбора JNI-колбэка выбора SAF-папки.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SafWireError {
    #[error("неизвестный код исхода SAF-пикера: {0}")]
    UnknownOutcome(i32),
    #[error("для выбранного SAF-каталога отсутствует tree_uri")]
    MissingTreeUri,
}

/// Разбирает аргументы `ShellBridge.nativeSafDirectoryPicked` в [`SafPickResult`].
pub fn decode_saf_pick_result(
    id: i64,
    outcome_code: i32,
    tree_uri: Option<String>,
    label: Option<String>,
    is_removable_usb: bool,
    error: Option<String>,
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
        OUTCOME_UNAVAILABLE => SafPickOutcome::Unavailable {
            reason: error.unwrap_or_else(|| "системный выбор папки недоступен".to_owned()),
        },
        other => return Err(SafWireError::UnknownOutcome(other)),
    };
    Ok(SafPickResult {
        id: request_id,
        outcome,
    })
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
            None,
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

        let cancelled = decode_saf_pick_result(8, OUTCOME_CANCELLED, None, None, false, None).expect("cancelled");
        assert_eq!(cancelled.outcome, SafPickOutcome::Cancelled);

        let unavailable = decode_saf_pick_result(
            9,
            OUTCOME_UNAVAILABLE,
            None,
            None,
            false,
            Some("нет файлового менеджера".to_owned()),
        )
        .expect("unavailable");
        assert_eq!(
            unavailable.outcome,
            SafPickOutcome::Unavailable {
                reason: "нет файлового менеджера".to_owned()
            }
        );

        assert_eq!(
            decode_saf_pick_result(10, OUTCOME_SELECTED, None, None, false, None),
            Err(SafWireError::MissingTreeUri)
        );
        assert_eq!(
            decode_saf_pick_result(11, 99, None, None, false, None),
            Err(SafWireError::UnknownOutcome(99))
        );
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
