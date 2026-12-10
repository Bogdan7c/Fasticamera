//! Когда в простое опрашивать носитель видео (`VD15`) — чистая политика без ввода-вывода.
//!
//! Раньше носитель (JNI SAF + `StatFs`) опрашивался раз в секунду всю жизнь экрана — и в `PHOTO`, и в фоне, и
//! заново при каждой смене битрейта. Теперь:
//! * по событию: смена носителя, вход в `VIDEO`, возвращение приложения, конец записи или отказ старта;
//! * по таймеру — редко и только для съёмных носителей (SAF-папка, USB OTG), только в `VIDEO` и на экране;
//! * смена битрейта/формата при свежем знании о свободных байтах — пересчёт остатка без нового опроса;
//! * в `PHOTO` и в фоне — никогда.

use std::time::{Duration, Instant};

use video_contract::{AudioFormat, LowSpaceWarningThreshold, StorageDestination, VideoBitrateKbps};
use video_output::StoragePreflightSnapshot;

use super::config::AppPresence;
use crate::camera_screen_video::ScreenVideoMode;

/// Всё, от чего зависит расчёт остатка времени (кроме свободных байт): смена — пересчёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SpaceBudgetKey {
    pub(super) video_bitrate: VideoBitrateKbps,
    pub(super) audio_format: AudioFormat,
    pub(super) records_audio: bool,
    pub(super) warning_threshold: LowSpaceWarningThreshold,
}

/// Условия, при которых решается вопрос об опросе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WatchConditions {
    pub(super) destination: StorageDestination,
    pub(super) screen_mode: ScreenVideoMode,
    pub(super) presence: AppPresence,
}

impl WatchConditions {
    fn allows_probing(&self) -> bool {
        self.screen_mode == ScreenVideoMode::VideoMode && self.presence == AppPresence::Foreground
    }
}

/// Что сделать с носителем сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StorageAction {
    /// Опросить носитель (JNI/SAF/`StatFs`).
    Probe,
    /// Пересчитать остаток по известным свободным байтам (битрейт или порог сменились).
    Recompute,
    /// Ничего не делать.
    Nothing,
}

struct CachedProbe {
    snapshot: StoragePreflightSnapshot,
    probed_at: Instant,
    key: SpaceBudgetKey,
}

/// Знание о носителе в простое и решение, когда его обновлять.
pub(super) struct StorageWatch {
    recheck_every: Duration,
    free_bytes_fresh_for: Duration,
    cached: Option<CachedProbe>,
    /// Произошло событие, после которого знание о носителе надо обновить при первой возможности.
    refresh_requested: bool,
    last_conditions: Option<WatchConditions>,
}

impl StorageWatch {
    pub(super) fn new(recheck_every: Duration, free_bytes_fresh_for: Duration) -> Self {
        Self {
            recheck_every,
            free_bytes_fresh_for,
            cached: None,
            refresh_requested: true,
            last_conditions: None,
        }
    }

    /// Запоминает текущие условия; смена носителя, вход в `VIDEO` и возвращение на экран — события опроса.
    pub(super) fn observe(&mut self, conditions: &WatchConditions) {
        if let Some(previous) = &self.last_conditions {
            let destination_changed = previous.destination != conditions.destination;
            let entered_video = previous.screen_mode != ScreenVideoMode::VideoMode
                && conditions.screen_mode == ScreenVideoMode::VideoMode;
            let came_back =
                previous.presence == AppPresence::Background && conditions.presence == AppPresence::Foreground;
            if destination_changed || entered_video || came_back {
                self.refresh_requested = true;
            }
        }
        self.last_conditions = Some(conditions.clone());
    }

    /// Знание о носителе устарело по событию (конец записи, отказ старта): обновить при первой возможности.
    pub(super) fn request_refresh(&mut self) {
        self.refresh_requested = true;
    }

    /// Решение на этот момент.
    pub(super) fn decide(&self, now: Instant, conditions: &WatchConditions, key: SpaceBudgetKey) -> StorageAction {
        if !conditions.allows_probing() {
            return StorageAction::Nothing;
        }
        let Some(cached) = &self.cached else {
            return StorageAction::Probe;
        };
        if self.refresh_requested || cached.snapshot.destination != conditions.destination {
            return StorageAction::Probe;
        }
        let age = now.saturating_duration_since(cached.probed_at);
        if is_removable(&conditions.destination) && age >= self.recheck_every {
            return StorageAction::Probe;
        }
        if cached.key != key {
            return if age < self.free_bytes_fresh_for && cached.snapshot.ready_report().is_some() {
                StorageAction::Recompute
            } else {
                StorageAction::Probe
            };
        }
        StorageAction::Nothing
    }

    /// Через сколько стоит проснуться ради опроса (без событий).
    pub(super) fn next_check_in(&self, now: Instant, conditions: &WatchConditions) -> Duration {
        if !conditions.allows_probing() || !is_removable(&conditions.destination) {
            return self.recheck_every;
        }
        match &self.cached {
            Some(cached) => self
                .recheck_every
                .saturating_sub(now.saturating_duration_since(cached.probed_at)),
            None => Duration::ZERO,
        }
    }

    /// Сохраняет итог настоящего опроса.
    pub(super) fn store_probe(&mut self, snapshot: StoragePreflightSnapshot, probed_at: Instant, key: SpaceBudgetKey) {
        self.cached = Some(CachedProbe {
            snapshot,
            probed_at,
            key,
        });
        self.refresh_requested = false;
    }

    /// Сохраняет пересчёт по прежним свободным байтам (время опроса не меняется: байты не свежее, чем были).
    pub(super) fn store_recompute(&mut self, snapshot: StoragePreflightSnapshot, key: SpaceBudgetKey) {
        if let Some(cached) = &mut self.cached {
            cached.snapshot = snapshot;
            cached.key = key;
        }
    }

    /// Последний снимок носителя, если он про текущий носитель (про прежний носитель знание не годится).
    pub(super) fn snapshot_for(&self, destination: &StorageDestination) -> Option<&StoragePreflightSnapshot> {
        self.cached
            .as_ref()
            .map(|cached| &cached.snapshot)
            .filter(|snapshot| snapshot.destination == *destination)
    }
}

/// Съёмный носитель, который может исчезнуть без участия приложения.
fn is_removable(destination: &StorageDestination) -> bool {
    matches!(
        destination,
        StorageDestination::UsbOtgSaf(_) | StorageDestination::CustomSafFolder(_)
    )
}

#[cfg(test)]
#[path = "storage_watch_tests.rs"]
mod tests;
