//! `stab_control`: управляющие вызовы стабилизатора, которые меняют его память.
//!
//! Без них повтор на ПК не узнает, что стабилизатор сбросили или сменили ориентацию посреди записи.

use serde::{Deserialize, Serialize};

use super::vocab::{StabControlOp, StabOrientation};

/// Запись `stab_control`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StabControlRecord {
    pub instance: u32,
    pub op: StabControlOp,
    /// Ориентация, если вызов её задаёт.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<StabOrientation>,
    /// Перед подачей какого кадра (`frame_id`) случился вызов.
    pub before_frame_id: u64,
}
