//! Курсор по дорожке сцены: какие отсчёты уже «наступили» на часах ПК.
//!
//! Метка отсчёта переводится на часы ПК отрезком [`Leg`]; отсчёт отдаётся, когда эта метка наступила. Курсор у
//! каждой подписки свой.

use std::ops::Range;

use crate::timeline::{Leg, LegId, LegKind};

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

    /// Метки прогона для отсчётов стоп-кадра: в темпе датчика после уже отданных, не позже `now_pc_ns` и горизонта
    /// стоп-кадра. Значения у них — от неподвижного телефона, их даёт вызывающий. Не стоп-кадр — пусто.
    pub(super) fn take_still(&mut self, leg: &Leg, period_ns: i64, now_pc_ns: i64) -> impl Iterator<Item = i64> {
        let (mut next, until) = match leg.kind {
            LegKind::Still {
                frame_pc_ns,
                horizon_ns,
            } => {
                let until = horizon_ns.min(now_pc_ns).min(leg.pc_end_ns.unwrap_or(i64::MAX));
                let first = if self.last_pc_ns == i64::MIN {
                    // Подписка открыта на стоп-кадре: как у включённого датчика, есть немного истории.
                    frame_pc_ns.max(self.born_pc_ns).saturating_sub(self.prehistory_ns)
                } else {
                    self.last_pc_ns.saturating_add(period_ns)
                };
                // После прыжка часов досылается не больше предыстории: кольцу потребителя старее не нужно.
                (first.max(until.saturating_sub(self.prehistory_ns)), until)
            }
            LegKind::Running | LegKind::Resumed => (1, 0),
        };
        let period_ns = period_ns.max(1);
        let stamps: Vec<i64> = std::iter::from_fn(|| {
            (next <= until).then(|| {
                let stamp = next;
                next = next.saturating_add(period_ns);
                stamp
            })
        })
        .collect();
        if let Some(&last) = stamps.last() {
            self.last_pc_ns = last;
        }
        stamps.into_iter()
    }
}

/// Средний шаг дорожки, нс: в этом темпе идут отсчёты стоп-кадра. `None` — по одному отсчёту темпа не узнать.
pub(super) fn typical_period_ns<Value>(track: &[Stamped<Value>]) -> Option<i64> {
    let intervals = i64::try_from(track.len().checked_sub(1)?).ok()?;
    let span = track.last()?.scene_ns.saturating_sub(track.first()?.scene_ns);
    span.checked_div(intervals).filter(|period| *period > 0)
}

/// Показание дорожки, действующее в момент `scene_ns`: последнее не позже него, а до начала дорожки — первое.
pub(super) fn value_at<Value: Copy>(track: &[Stamped<Value>], scene_ns: i64) -> Option<Value> {
    let passed = track.partition_point(|sample| sample.scene_ns <= scene_ns);
    track.get(passed.saturating_sub(1)).map(|sample| sample.value)
}
