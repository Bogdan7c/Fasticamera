//! Общие подставные данные для тестов сценария `video-budget` в режиме RAW-сцены: временный каталог сцен и
//! настоящие сцены формата, собранные синтетическим писателем (без камеры и телефона).

use std::path::{Path, PathBuf};

use raw_series::scene::synthetic::{SyntheticContent, SyntheticScenePlan, SyntheticTruth, write_synthetic_scene};
use raw_series::scene::{SceneEnding, SceneId};

/// Временный каталог сцен: стирается при уничтожении.
pub struct ScenesRoot {
    path: PathBuf,
}

impl ScenesRoot {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fasticamera-raw-scene-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("каталог сцен создаётся");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Пишет в каталог закрытую сцену по плану; возвращает правду о ней.
    pub fn write_scene(&self, name: &str, plan: SyntheticScenePlan) -> SyntheticTruth {
        let plan = SyntheticScenePlan {
            scene_id: SceneId::new(name).expect("имя сцены годится"),
            ..plan
        };
        write_synthetic_scene(&self.path.join(name), &plan).expect("синтетическая сцена записана")
    }

    /// Простая закрытая сцена: одна камера, `frames` кадров, остановка человеком, полный ответ камеры у каждого кадра.
    pub fn write_plain(&self, name: &str, frames: u32) -> SyntheticTruth {
        let plan = SyntheticScenePlan {
            content: SyntheticContent {
                raw_results: true,
                ..SyntheticContent::default()
            },
            ..SyntheticScenePlan::plain(SceneId::new(name).expect("имя"), frames)
        };
        self.write_scene(name, plan)
    }

    /// Сцена с заданным исходом (потеря рекордера, предел объёма и т. д.).
    pub fn write_ending(&self, name: &str, frames: u32, ending: SceneEnding) -> SyntheticTruth {
        let plan = SyntheticScenePlan {
            ending,
            ..SyntheticScenePlan::plain(SceneId::new(name).expect("имя"), frames)
        };
        self.write_scene(name, plan)
    }

    /// Сцена «со всем, что умеет формат» (пауза, смена объектива, вторая камера, потери, датчики).
    pub fn write_everything(&self, name: &str) -> SyntheticTruth {
        let plan = SyntheticScenePlan::everything(SceneId::new(name).expect("имя"));
        self.write_scene(name, plan)
    }
}

impl Drop for ScenesRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
