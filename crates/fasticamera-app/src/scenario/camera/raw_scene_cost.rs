//! Цена записи RAW-сцены: сколько стоило копирование полных ответов камеры и что сценарий достать не может (sim-04).
//!
//! Цена нужна, чтобы замер «сцена включена» не врал: если копия ответа на потоке колбэка камеры занимает миллисекунды,
//! это видно здесь, а не выясняется по потерянным кадрам.
//!
//! Что берётся откуда:
//! * копии полного ответа камеры — из живого счётчика бэкенда ([`FullResultSnapshot`]): снимок «до» берётся, когда
//!   экран успокоился, «после» — когда сцена прочитана; в отчёт идёт РАЗНОСТЬ (счётчики накопительные). Копии идут,
//!   пока тумблер «RAW Scene» включён, поэтому окно разности — «от готовности экрана до чтения сцены», с ожиданием
//!   `Record` в начале; в имени окна это сказано (`window`);
//! * датчики — из итога манифеста сцены ([`super::raw_scene_findings::SensorFacts`]);
//! * цена рекордера и счёт датчиков — из итога закрытия сцены (`raw_scene_recorder_cost`), упоры пула приёмника кадров —
//!   из итога манифеста; чего в этом прогоне получить не удалось, называет список [`uncaptured_costs`] с причиной.
//!   Молчаливого нуля вместо «не измерено» в отчёте нет.

use camera_android::FullResultSnapshot;
use raw_frame_stream::{HubLockCounters, LockTimeCounters};
use serde::Serialize;

use super::raw_scene_plan::{SkippedItem, SkippedSection};

/// Окно, за которое берётся разность живых счётчиков.
pub const COST_WINDOW: &str = "from_screen_settled_to_scene_read";

/// Копирование полных ответов камеры за окно.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FullResultCost {
    /// Окно разности ([`COST_WINDOW`]).
    pub window: &'static str,
    /// Сколько копий ответа снято на потоке колбэка камеры.
    pub copies: u64,
    /// Сколько раз платформа отказала в копии: кадр остался без полного ответа.
    pub copy_failures: u64,
    /// Время копий на потоке колбэка: сумма за окно, мс.
    pub callback_thread_ms_total: f64,
    /// Среднее на копию, мс; `None` — копий не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_thread_ms_avg: Option<f64>,
    /// Самая долгая копия С НАЧАЛА ПРОЦЕССА, мс: максимум накопительный, по разности его не взять. Если он попал в
    /// окно, он здесь же; если случился раньше окна, число больше правды окна, и подпись в имени поля это говорит.
    pub callback_thread_ms_max_since_process_start: f64,
    /// Капель полного ответа записано на потоке рекордера за окно.
    pub blobs_written: u64,
    pub blob_bytes_written: u64,
    /// Записи, которые платформа не отдала при обходе или с неизвестным типом.
    pub blob_entries_skipped: u64,
    /// Капли, которые вышли пустыми.
    pub blob_failures: u64,
}

impl FullResultCost {
    /// Разность счётчиков между двумя снимками. Счётчик не бывает меньше прежнего; если стал (перезапуск
    /// диагностики), разность насыщается нулём, а не уходит в переполнение.
    pub fn between(before: &FullResultSnapshot, after: &FullResultSnapshot) -> Self {
        let copies = after.copies.saturating_sub(before.copies);
        let nanos_total = after.copy_nanos_total.saturating_sub(before.copy_nanos_total);
        Self {
            window: COST_WINDOW,
            copies,
            copy_failures: after.copy_failures.saturating_sub(before.copy_failures),
            callback_thread_ms_total: round_ms(nanos_total),
            callback_thread_ms_avg: (copies > 0).then(|| round_ms(nanos_total / copies)),
            callback_thread_ms_max_since_process_start: round_ms(after.copy_nanos_max),
            blobs_written: after.blobs_written.saturating_sub(before.blobs_written),
            blob_bytes_written: after.blob_bytes_written.saturating_sub(before.blob_bytes_written),
            blob_entries_skipped: after.blob_entries_skipped.saturating_sub(before.blob_entries_skipped),
            blob_failures: after.blob_failures.saturating_sub(before.blob_failures),
        }
    }
}

/// Замок хаба потока кадров у одной роли за окно.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RoleLockCost {
    /// Сколько проходов за окно.
    pub samples: u64,
    /// Сумма за окно, мс.
    pub total_ms: f64,
    /// Среднее на проход, мс; `None` — проходов не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_ms: Option<f64>,
    /// Самый долгий проход С НАЧАЛА ПРОЦЕССА, мс (максимум накопительный, по разности не берётся).
    pub max_ms_since_process_start: f64,
}

impl RoleLockCost {
    fn between(before: &LockTimeCounters, after: &LockTimeCounters) -> Self {
        let samples = after.samples.saturating_sub(before.samples);
        let nanos_total = after.total_nanos.saturating_sub(before.total_nanos);
        Self {
            samples,
            total_ms: round_ms(nanos_total),
            avg_ms: (samples > 0).then(|| round_ms(nanos_total / samples)),
            max_ms_since_process_start: round_ms(after.max_nanos),
        }
    }
}

/// Цена замка хаба основного потока за окно (E101): мешает ли запись сцены потоку камеры.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HubLockCost {
    /// Окно разности ([`COST_WINDOW`]).
    pub window: &'static str,
    /// Сколько поток камеры ждал замок, пока его держали рендер, рекордер и управление.
    pub camera_wait: RoleLockCost,
    pub camera_hold: RoleLockCost,
    pub consumers_wait: RoleLockCost,
    pub consumers_hold: RoleLockCost,
}

impl HubLockCost {
    /// Разность между двумя снимками (насыщается нулём, как у [`FullResultCost::between`]).
    pub fn between(before: &HubLockCounters, after: &HubLockCounters) -> Self {
        Self {
            window: COST_WINDOW,
            camera_wait: RoleLockCost::between(&before.camera_wait, &after.camera_wait),
            camera_hold: RoleLockCost::between(&before.camera_hold, &after.camera_hold),
            consumers_wait: RoleLockCost::between(&before.consumers_wait, &after.consumers_wait),
            consumers_hold: RoleLockCost::between(&before.consumers_hold, &after.consumers_hold),
        }
    }
}

fn round_ms(nanos: u64) -> f64 {
    (nanos as f64 / 10_000.0).round() / 100.0
}

/// Что сценарий в этом прогоне получил из того, что принадлежит другим владельцам.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostCapture {
    /// Служба сцены оставила итог закрытия под именем найденной сцены (цена рекордера, счёт датчиков).
    pub recorder_closing: bool,
    /// Сцена прочитана читателем формата до итога манифеста (упоры пула приёмника кадров).
    pub scene_read: bool,
}

/// Что цены в этом прогоне НЕ получено и почему. Полученное в список не входит; пустой список — измерено всё.
/// Нули вместо «не измерено» в отчёт не попадают.
pub fn uncaptured_costs(capture: CostCapture) -> Vec<SkippedItem> {
    let mut items = Vec::new();
    if !capture.recorder_closing {
        const WHY: &str =
            "итога закрытия сцены у сценария нет: сцена не началась, не закрыта службой сцены или не найдена по имени";
        for section in [
            SkippedSection::RecorderPhaseTimings,
            SkippedSection::RecorderCounters,
            SkippedSection::SensorSubscriptionRejects,
        ] {
            items.push(SkippedItem::not_captured(section, WHY));
        }
    }
    if !capture.scene_read {
        items.push(SkippedItem::not_captured(
            SkippedSection::ReaderPoolExhaustions,
            "сцена не прочитана читателем формата: итога манифеста со счётчиком упоров пула нет",
        ));
    }
    items
}

#[cfg(test)]
#[path = "raw_scene_cost_tests.rs"]
mod tests;
