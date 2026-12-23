//! Что сверяется: кадры сцены, граница разгона и пары «кадр сцены ↔ кадр прогона» из `replay.jsonl`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use camera_contract::capture_result::SensorTimestamp;
use scene_inputs::{FramePhase, SceneInputs, SceneItem, SceneStream, WarmUpBoundary};
use serde_json::Value;

/// Кадры сцены основного потока по порядку и граница разгона.
#[derive(Debug, Clone)]
pub(super) struct SceneFrames {
    /// Метки сенсора; номер кадра в отчёте — место в этом списке.
    pub(super) sensor_ns: Vec<i64>,
    /// Первый кадр полезной части (FR85); `None` — вся сцена один разгон. Неизвестная граница — с нуля.
    pub(super) first_useful_frame: Option<usize>,
}

impl SceneFrames {
    /// Читает ленту открытой сцены.
    pub(super) fn of(scene: &SceneInputs) -> Result<Self, String> {
        let failed = |error: scene_inputs::SceneReadError| format!("кадры сцены не читаются: {error}");
        let mut sensor_ns = Vec::new();
        for item in scene.timeline() {
            if let SceneItem::Frame(frame) = item.map_err(failed)?
                && frame.stream == SceneStream::Main
            {
                sensor_ns.push(frame.passport.sensor_timestamp.as_nanos());
            }
        }
        let first_useful_frame = first_useful_frame(&sensor_ns, &scene.brief().warm_up);
        Ok(Self {
            sensor_ns,
            first_useful_frame,
        })
    }
}

fn first_useful_frame(sensor_ns: &[i64], warm_up: &WarmUpBoundary) -> Option<usize> {
    if matches!(warm_up, WarmUpBoundary::Unknown { .. }) {
        return Some(0);
    }
    sensor_ns
        .iter()
        .position(|ns| warm_up.phase_of(SensorTimestamp::from_nanos(*ns)) == FramePhase::Useful)
}

/// Пары часов из журнала проигрывателя.
#[derive(Debug, Clone, Default)]
pub(super) struct Replay {
    /// Кадры материала: метка сцены → метка прогона.
    pub(super) material: BTreeMap<i64, i64>,
    /// Все поданные кадры, включая повторы стоп-кадра: метка прогона → сдвиг «сцена − прогон».
    offsets: BTreeMap<i64, i64>,
    /// Идентификаторы сцен, названные кадрами.
    pub(super) scenes: Vec<String>,
}

impl Replay {
    /// Читает `replay.jsonl`.
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{} не читается: {error}", path.display());
        let mut replay = Self::default();
        for line in BufReader::new(File::open(path).map_err(failed)?).lines() {
            let line = line.map_err(failed)?;
            let row: Value = serde_json::from_str(&line).map_err(|error| format!("{}: {error}", path.display()))?;
            replay.take(&row);
        }
        Ok(replay)
    }

    /// Учитывает строку журнала проигрывателя; не кадр основной камеры — мимо.
    pub(super) fn take(&mut self, row: &Value) {
        if row["kind"] != "frame" || row["scene_stream"] != "main" || row["outcome"] != "delivered" {
            return;
        }
        let (Some(scene_ns), Some(pc_ns)) = (row["scene_ns"].as_i64(), row["pc_ns"].as_i64()) else {
            return;
        };
        self.offsets.insert(pc_ns, scene_ns - pc_ns);
        if row["repeat"].is_null() {
            self.material.insert(scene_ns, pc_ns);
        }
        if let Some(scene) = row["scene"].as_str()
            && !self.scenes.iter().any(|known| known == scene)
        {
            self.scenes.push(scene.to_owned());
        }
    }

    /// Переводит метку часов прогона в часы сцены. Метка поданного кадра переводится по своей паре; прочие метки
    /// (окно гироскопа и тому подобное) лежат рядом с кадром записи и берут его сдвиг `frame_offset`: сдвиг меняется
    /// между отрезками, одной константой его не считать.
    pub(super) fn to_scene_ns(&self, pc_ns: i64, frame_offset: i64) -> i64 {
        pc_ns + self.offsets.get(&pc_ns).copied().unwrap_or(frame_offset)
    }
}
