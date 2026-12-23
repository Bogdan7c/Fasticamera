//! Стадии сводок: «не работала», «отказала» и «не записана» — три разных исхода. Чистые функции.
//!
//! Стадии, которой нет в текущем режиме (например, пространственной чистки), не пишет ни одна сторона — это
//! совпадение, а не пробел, но только когда слой сводки включён у обеих сторон и ни одна не сообщила об отказе
//! (`shader_summary_unavailable`, словарь — `render-loop/.../journal/summary_failure.rs`).

use std::collections::BTreeSet;

use super::journal::{SUMS_KIND_PREFIX, SideLog};
use super::report::{Side, SystemVerdict};

/// Вид записи об отказе сводки.
const UNAVAILABLE_KIND: &str = "shader_summary_unavailable";

/// Слой журнала, которым пишется стадия `stage`; `None` — стадия этой сверке неизвестна.
pub(super) fn layer_of(stage: &str) -> Option<&'static str> {
    match stage {
        "video_tail" | "front_levels" => Some("processing_zoom"),
        "video_warp" => Some("stabilization"),
        "ae_tiles" => Some("exposure"),
        "denoise_hot" | "denoise_temporal" | "denoise_readout" | "denoise_spatial" => Some("denoise"),
        _ => None,
    }
}

/// Отказы сводки стадии: у кого и почему.
#[derive(Debug, Default)]
pub(super) struct Failures {
    phone: BTreeSet<String>,
    port: BTreeSet<String>,
}

impl Failures {
    /// Отказы стадии вида `kind` (`sums:<стадия>`) в обоих журналах.
    pub(super) fn of(kind: &str, phone: &SideLog, port: &SideLog) -> Self {
        let stage = kind.strip_prefix(SUMS_KIND_PREFIX).unwrap_or(kind);
        // Варп считает тот же проход, что и хвост: сборка и чтение отказывают под именем `video_tail`.
        let named = |name: &str| name == stage || (stage == "video_warp" && name == "video_tail");
        let reasons = |log: &SideLog| {
            log.records
                .iter()
                .filter(|record| record.kind == UNAVAILABLE_KIND)
                .filter(|record| record.body["stage"].as_str().is_some_and(named))
                .map(|record| {
                    record.body["reason"]
                        .as_str()
                        .unwrap_or("причина не названа")
                        .to_owned()
                })
                .collect()
        };
        Self {
            phone: reasons(phone),
            port: reasons(port),
        }
    }

    /// Отказы словами; `None` — отказов не было.
    pub(super) fn words(&self) -> Option<String> {
        let words: Vec<String> = [("телефон", &self.phone), ("порт", &self.port)]
            .into_iter()
            .filter(|(_, reasons)| !reasons.is_empty())
            .map(|(side, reasons)| {
                let reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
                format!("{side}: {}", reasons.join(", "))
            })
            .collect();
        (!words.is_empty()).then(|| format!("сводка стадии недоступна ({})", words.join("; ")))
    }

    /// Что сказать о стадии при включённом у обеих сторон слое, не сравнивая; `None` — записи есть, сравнивать.
    pub(super) fn verdict_without_comparison(&self, phone_wrote: bool, port_wrote: bool) -> Option<SystemVerdict> {
        let lacking = match (
            !phone_wrote && !self.phone.is_empty(),
            !port_wrote && !self.port.is_empty(),
        ) {
            (true, true) => Some(Side::Both),
            (true, false) => Some(Side::Phone),
            (false, true) => Some(Side::Port),
            (false, false) => None,
        };
        match (lacking, self.words()) {
            (Some(lacking), Some(reason)) => Some(SystemVerdict::NothingToCompare { lacking, reason }),
            _ if !phone_wrote && !port_wrote => Some(SystemVerdict::NotRun),
            _ => None,
        }
    }
}
