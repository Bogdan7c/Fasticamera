//! Курсор по дорожке сцены: какие отсчёты уже «наступили» на часах ПК.
//!
//! Метка отсчёта переводится на часы ПК отрезком [`Leg`]; отсчёт отдаётся, когда эта метка наступила. Курсор у
//! каждой подписки свой.

use std::ops::Range;

use crate::timeline::{Leg, LegId};

/// Значение с меткой сцены (нс, часы телефона).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Stamped<Value> {
    pub(super) scene_ns: i64,
    pub(super) value: Value,
}

/// Положение одной подписки в дорожке.
#[derive(Debug)]
pub(super) struct TrackCursor {
    /// Когда подписка открыта, часы ПК.
    born_pc_ns: i64,
    /// Сколько истории перед началом отрезка отдать, нс (на телефоне датчик к этому моменту уже работал бы).
    prehistory_ns: i64,
    leg: Option<LegId>,
    next: usize,
    /// Метка ПК последнего отданного: кольцо потребителя старое и равное не примет.
    last_pc_ns: i64,
}

impl TrackCursor {
    pub(super) fn new(born_pc_ns: i64, prehistory_ns: i64) -> Self {
        Self {
            born_pc_ns,
            prehistory_ns,
            leg: None,
            next: 0,
            last_pc_ns: i64::MIN,
        }
    }

    /// Номера отсчётов `track`, чьи метки наступили к `now_pc_ns` и ещё не отданы. `track` упорядочена по времени и
    /// принадлежит сцене отрезка `leg`. Потребитель получает метку `leg.to_pc(scene_ns)`.
    pub(super) fn take_due<Value>(&mut self, leg: &Leg, track: &[Stamped<Value>], now_pc_ns: i64) -> Range<usize> {
        if self.leg != Some(leg.id) {
            self.leg = Some(leg.id);
            // Подписка старше отрезка: датчик «уже работал», отдаём предысторию. Отрезок шёл до подписки: только с
            // этого места, как у только что включённого датчика телефона.
            let from_scene_ns = if leg.pc_start_ns >= self.born_pc_ns {
                leg.scene_start_ns.saturating_sub(self.prehistory_ns)
            } else {
                leg.to_scene(self.born_pc_ns)
            };
            self.next = track.partition_point(|sample| sample.scene_ns < from_scene_ns);
        }
        // Законченный отрезок (замерли на последнем кадре, камера закрыта) дальше своего конца не течёт.
        let until_pc_ns = leg.pc_end_ns.map_or(now_pc_ns, |end| end.min(now_pc_ns));
        let until_scene_ns = leg.to_scene(until_pc_ns);
        let mut start = self.next.min(track.len());
        let end = start + track[start..].partition_point(|sample| sample.scene_ns <= until_scene_ns);
        start += track[start..end].partition_point(|sample| leg.to_pc(sample.scene_ns) <= self.last_pc_ns);
        self.next = end;
        if let Some(last) = track[start..end].last() {
            self.last_pc_ns = leg.to_pc(last.scene_ns);
        }
        start..end
    }
}
