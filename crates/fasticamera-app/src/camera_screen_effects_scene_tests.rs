//! Эффект «очистить RAW-сцены» (sim-04): исполнитель просит очистку, закрытые сцены удаляются на своём потоке, а чужое
//! и нечитаемое не трогается.

use std::time::{Duration, Instant};

use raw_series::scene::SceneId;
use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};

use super::*;
use crate::scene_recording::SceneCatalog;

fn scratch(label: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("fasticamera-effect-scenes-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("каталог теста");
    path
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_clear_effect_removes_closed_scenes_in_the_background_and_leaves_the_rest() {
    let root = scratch("clear");
    let closed = root.join("closed-scene");
    std::fs::create_dir_all(&closed).expect("каталог сцены");
    write_synthetic_scene(
        &closed,
        &SyntheticScenePlan::plain(SceneId::new("closed-scene").expect("имя"), 3),
    )
    .expect("синтетическая сцена записана");
    let stranger = root.join("not-a-scene");
    std::fs::create_dir_all(&stranger).expect("чужой каталог");
    std::fs::write(stranger.join("keep.txt"), b"keep").expect("файл");

    let (executor, _rig) = build_executor(Behavior::default());
    let mut executor = executor.with_scene_cleaner(SceneCatalog::new(root.clone()).cleaner());

    let feedback = executor.execute(vec![Effect::ClearRawScenes]);

    assert!(feedback.is_empty(), "экрану отвечать нечего: исход — в логе");
    wait_until("закрытая сцена удалена", || !closed.exists());
    assert!(
        stranger.join("keep.txt").exists(),
        "каталог, который не читается как сцена, не тронут"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_clear_effect_without_a_scene_platform_is_a_logged_no_op_not_a_panic() {
    let (mut executor, _rig) = build_executor(Behavior::default());
    assert!(executor.execute(vec![Effect::ClearRawScenes]).is_empty());
}
