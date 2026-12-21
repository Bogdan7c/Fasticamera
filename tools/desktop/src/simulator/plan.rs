//! Какие сцены открыть: имя или путь сцены от человека и файл виртуального устройства в папке данных.
//!
//! Читает файл сам проигрыватель ([`VirtualDevicePlan::load`]); здесь — только запись (пути абсолютные).

use std::path::{Path, PathBuf};

use replay_camera::device::VirtualDevicePlan;
use serde_json::{Map, Value, json};

/// Сцена, названная человеком: путь к каталогу или имя в папке сцен.
///
/// Существующий каталог (относительный — от `current_dir`) берётся как есть; иначе это имя сцены в `scenes_root`.
pub fn resolve_scene(name_or_path: &str, scenes_root: &Path, current_dir: &Path) -> PathBuf {
    let as_path = current_dir.join(name_or_path);
    // Голое имя без разделителей — всегда имя сцены, даже если рядом случайно лежит такой же каталог.
    let looks_like_path = name_or_path.contains(std::path::MAIN_SEPARATOR) || name_or_path.starts_with('.');
    if looks_like_path {
        as_path
    } else {
        scenes_root.join(name_or_path)
    }
}

/// Пишет план в `virtual-device.json`.
pub fn save_plan(path: &Path, plan: &VirtualDevicePlan) -> std::io::Result<()> {
    let cameras: Map<String, Value> = plan
        .cameras
        .iter()
        .map(|(camera, substitution)| {
            let mut entry = json!({ "scene": substitution.scene });
            if let Some(inside) = &substitution.camera {
                entry["camera"] = json!(inside.as_str());
            }
            (camera.as_str().to_owned(), entry)
        })
        .collect();
    let document = json!({ "scene": plan.scene, "cameras": cameras });
    std::fs::write(path, format!("{document:#}\n"))
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
