use std::path::Path;

use camera_contract::ids::CameraId;
use replay_camera::device::{PLAN_FILE_NAME, Substitution, VirtualDevicePlan};

use super::*;
use crate::test_dirs::ScratchDir;

#[test]
fn a_name_means_the_scenes_folder_and_a_path_is_taken_as_is() {
    let root = Path::new("/scenes");
    let here = Path::new("/work");
    assert_eq!(
        resolve_scene("20260101T000000Z", root, here),
        Path::new("/scenes/20260101T000000Z")
    );
    assert_eq!(resolve_scene("/x/y", root, here), Path::new("/x/y"));
    assert_eq!(resolve_scene("./y", root, here), Path::new("/work/./y"));
}

#[test]
fn saved_plan_is_read_back_by_the_player_unchanged() {
    let scratch = ScratchDir::new("plan").unwrap();
    let mut plan = VirtualDevicePlan::single("/scenes/main");
    plan.cameras.insert(
        CameraId::new("1").unwrap(),
        Substitution {
            scene: "/scenes/front".into(),
            camera: Some(CameraId::new("2").unwrap()),
        },
    );
    let path = scratch.path().join(PLAN_FILE_NAME);

    save_plan(&path, &plan).unwrap();

    assert_eq!(VirtualDevicePlan::load(&path).unwrap(), plan);
}
