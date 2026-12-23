//! Раскладка журнала одной стороны по сверяемым кадрам.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use super::journal::{Record, SideLog};
use super::systems::{Binding, KindSpec};

/// Журнал стороны, разложенный по кадрам: все списки и номера — по месту кадра в списке сверяемых.
pub(super) struct SideTimeline<'log> {
    log: &'log SideLog,
    /// Метка кадра в часах этой стороны.
    own_ns: Vec<i64>,
    /// Обратный поиск: метка → место кадра.
    places: HashMap<i64, usize>,
    /// Обработал ли конвейер кадр (`video_step` с отправленной работой).
    pub(super) processed: Vec<bool>,
}

/// Записи одного вида по кадрам.
pub(super) type PerFrame = Vec<Vec<Value>>;

impl<'log> SideTimeline<'log> {
    pub(super) fn new(log: &'log SideLog, own_ns: Vec<i64>) -> Self {
        let places: HashMap<i64, usize> = own_ns.iter().enumerate().map(|(place, ns)| (*ns, place)).collect();
        let mut processed = vec![false; own_ns.len()];
        for record in &log.records {
            if record.kind == "video_step"
                && record.body["outcome"] == "submitted"
                && let Some(&place) = record.sensor_ns.and_then(|ns| places.get(&ns))
            {
                processed[place] = true;
            }
        }
        Self {
            log,
            own_ns,
            places,
            processed,
        }
    }

    /// Есть ли в журнале записи этого вида вообще (на кадрах или вне их).
    pub(super) fn writes(&self, kind: &str) -> bool {
        self.log.records.iter().any(|record| record.kind == kind)
    }

    /// Записи вида `spec` по кадрам.
    pub(super) fn per_frame(&self, spec: &KindSpec) -> PerFrame {
        let of_kind = self.log.records.iter().filter(|record| record.kind == spec.kind);
        match spec.binding {
            Binding::Frame => self.keyed(of_kind),
            Binding::FrameState => self.state_by_key(of_kind),
            Binding::OrderState => self.state_by_order(&spec.kind),
            Binding::MeasuredEvents => self.events_by_measurement(&spec.kind),
        }
    }

    fn keyed<'records>(&self, records: impl Iterator<Item = &'records Record>) -> PerFrame {
        let mut frames = vec![Vec::new(); self.own_ns.len()];
        for record in records {
            let Some(&place) = record.sensor_ns.and_then(|ns| self.places.get(&ns)) else {
                continue;
            };
            if let Some(body) = self.compared_body(record) {
                frames[place].push(body);
            }
        }
        frames
    }

    /// Что из записи сравнивается. У шага видео остальное — замеры, у ответов смысл имеет только опоздание.
    fn compared_body(&self, record: &Record) -> Option<Value> {
        match record.kind.as_str() {
            "video_step" => Some(json!({"outcome": record.body["outcome"], "route": record.body["route"]})),
            "answers_taken" => {
                let place = |field: &str| {
                    record.body[field]["sensor_ns"]
                        .as_i64()
                        .and_then(|ns| self.places.get(&ns))
                        .and_then(|&place| i64::try_from(place).ok())
                };
                let lag = place("taken_on").zip(place("source")).map(|(on, from)| on - from);
                Some(json!({ "lag_frames": lag }))
            }
            _ => Some(record.body.clone()),
        }
    }

    fn state_by_key<'records>(&self, records: impl Iterator<Item = &'records Record>) -> PerFrame {
        let mut states: BTreeMap<i64, &Value> = BTreeMap::new();
        // Записи идут в порядке отдачи: при двух на один кадр действует поздняя.
        for record in records {
            if let Some(ns) = record.sensor_ns {
                states.insert(ns, &record.body);
            }
        }
        self.own_ns
            .iter()
            .map(|ns| {
                states
                    .range(..=ns)
                    .next_back()
                    .map(|(_, body)| vec![(*body).clone()])
                    .unwrap_or_default()
            })
            .collect()
    }

    /// Проходит записи в порядке отдачи и называет каждой записи вида `kind` место среди кадров по последнему `camera_frame`.
    fn by_order(&self, kind: &str, mut take: impl FnMut(OrderPlace, &Value)) {
        let mut place = OrderPlace::Before;
        for record in &self.log.records {
            if record.kind == "camera_frame" {
                place = match record.sensor_ns.and_then(|ns| self.places.get(&ns)) {
                    Some(&found) => OrderPlace::Frame(found),
                    None if place == OrderPlace::Before => OrderPlace::Before,
                    None => OrderPlace::After,
                };
            } else if record.kind == kind {
                take(place, &record.body);
            }
        }
    }

    fn state_by_order(&self, kind: &str) -> PerFrame {
        let mut before = Vec::new();
        let mut changes: BTreeMap<usize, Value> = BTreeMap::new();
        self.by_order(kind, |place, body| match place {
            OrderPlace::Before => before = vec![body.clone()],
            OrderPlace::Frame(frame) => {
                changes.insert(frame, body.clone());
            }
            OrderPlace::After => {}
        });
        (0..self.own_ns.len())
            .map(|frame| {
                if let Some(body) = changes.get(&frame) {
                    before = vec![body.clone()];
                }
                before.clone()
            })
            .collect()
    }

    fn events_by_measurement(&self, kind: &str) -> PerFrame {
        let mut frames = vec![Vec::new(); self.own_ns.len()];
        self.by_order(kind, |place, body| {
            let snapshot = body["cause"]
                .as_str()
                .is_some_and(|cause| SNAPSHOT_CAUSES.contains(&cause));
            let measured = body["source"]["measured_sensor_ns"]
                .as_i64()
                .and_then(|ns| self.places.get(&ns).copied())
                .filter(|_| !snapshot);
            match (measured, place) {
                (Some(frame), _) | (None, OrderPlace::Frame(frame)) => frames[frame].push(body.clone()),
                (None, OrderPlace::Before | OrderPlace::After) => {}
            }
        });
        for events in &mut frames {
            events.sort_by(|one: &Value, other: &Value| one["line"].as_str().cmp(&other["line"].as_str()));
        }
        frames
    }
}

/// Поводы записи, у которой замер-источник не называет момент события: это снимок состояния на начало журнала.
const SNAPSHOT_CAUSES: [&str; 2] = ["journal_file_start", "layer_enabled"];

/// Где среди кадров стоит запись без ключа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrderPlace {
    /// До первого кадра материала.
    Before,
    /// После прихода этого кадра.
    Frame(usize),
    /// После конца материала.
    After,
}
