//! Материал из синтетической сцены: что записано, то и лежит в индексе подачи.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

use camera_source::SourceDevice;
use raw_series::scene::synthetic::{
    SyntheticInputs, SyntheticScenePlan, SyntheticTruth, write_synthetic_scene_with_inputs,
};
use raw_series::scene::{ConfigPart, SceneId, SceneStream};
use replay_camera::material::{MaterialError, MaterialGap, MaterialItem, SceneMaterial};

/// Временная папка теста; удаляется при выходе.
struct Scene {
    root: PathBuf,
    truth: SyntheticTruth,
}

impl Drop for Scene {
    fn drop(&mut self) {
        // Ошибку уборки временной папки показать некому, а тест уже решён.
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn everything(label: &str) -> Scene {
    let root = std::env::temp_dir().join(format!("material-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let plan = SyntheticScenePlan::everything(SceneId::new(label).expect("имя сцены"));
    let inputs = SyntheticInputs {
        camera_descriptions: Vec::new(),
        configs: vec![
            (
                ConfigPart::LaunchConfig,
                r#"{"build_type":"release","device":{"make":"OnePlus","model":"CPH2447"}}"#.to_owned(),
            ),
            (ConfigPart::Look, r#"{"look":1}"#.to_owned()),
        ],
        journal: None,
    };
    let truth = write_synthetic_scene_with_inputs(&root, &plan, &inputs).expect("сцена пишется");
    Scene { root, truth }
}

#[test]
fn runs_follow_cameras_and_every_frame_is_read_back() {
    let scene = everything("runs");
    let material = SceneMaterial::open(&scene.root).expect("сцена открывается");
    let layout = SyntheticScenePlan::everything(SceneId::new("x").expect("имя")).layout;

    let main: Vec<_> = material
        .runs(SceneStream::Main)
        .iter()
        .map(|run| run.camera.as_str())
        .collect();
    // Деление по шесть кадров на файл отрезки не рвёт: их ровно столько, сколько камер.
    assert_eq!(main, ["2", "3"]);
    let secondary: Vec<_> = material
        .runs(SceneStream::Secondary)
        .iter()
        .map(|run| run.camera.as_str())
        .collect();
    assert_eq!(secondary, ["1"]);

    for stream in [SceneStream::Main, SceneStream::Secondary] {
        let frames: Vec<_> = material.runs(stream).iter().flat_map(|run| run.frames()).collect();
        let truth = scene.truth.frames_of(stream);
        assert_eq!(frames.len(), truth.len(), "{stream}");
        for (frame, written) in frames.iter().zip(truth) {
            let header = written.header.frame;
            assert_eq!(frame.recorded_sequence, header.sequence);
            assert_eq!(frame.scene_ns, header.sensor_timestamp.as_nanos());
            assert_eq!(frame.capture, header.capture.details().map(|details| details.result));
            assert_eq!(frame.color, header.capture.details().map(|details| details.color));
            let mut bytes = vec![0; frame.layout.frame_bytes];
            frame.bytes.read_into(&mut bytes).expect("байты читаются");
            assert_eq!(bytes, layout.frame_bytes(stream, header.sequence));
            assert_eq!(frame.layout.row_stride_bytes, 24);
            assert!(frame.raw_result.is_some() == frame.capture.is_some());
        }
    }
}

#[test]
fn gaps_stand_between_frames_with_their_own_kind() {
    let scene = everything("gaps");
    let material = SceneMaterial::open(&scene.root).expect("сцена открывается");
    let gaps: Vec<_> = material
        .runs(SceneStream::Main)
        .iter()
        .flat_map(|run| &run.items)
        .filter_map(|item| match item {
            MaterialItem::Gap(gap) => Some(gap),
            MaterialItem::Frame(_) => None,
        })
        .collect();
    assert!(
        matches!(
            gaps.as_slice(),
            [MaterialGap::CameraLost { frames: 1 }, MaterialGap::Paused { .. }]
        ),
        "{gaps:?}"
    );
}

#[test]
fn scene_names_its_device_settings_and_warm_up_end() {
    let scene = everything("facts");
    let material = SceneMaterial::open(&scene.root).expect("сцена открывается");

    assert_eq!(
        material.device(),
        Some(&SourceDevice {
            make: "OnePlus".to_owned(),
            model: "CPH2447".to_owned(),
        })
    );
    assert_eq!(material.settings().look.as_deref(), Some(r#"{"look":1}"#));
    assert!(
        material
            .settings()
            .app_settings
            .as_deref()
            .is_some_and(|text| text.contains("fps"))
    );
    assert!(material.settings().white.is_some());
    let end = scene.truth.warm_up_end.expect("разгон кончился");
    assert_eq!(material.first_useful_frame_ns(), Some(end.sensor_timestamp.as_nanos()));
    assert!(material.has_audio());
}

#[test]
fn missing_scene_is_an_error_with_a_reason() {
    let missing = std::env::temp_dir().join("material-no-such-scene");
    assert!(matches!(SceneMaterial::open(&missing), Err(MaterialError::Scene(_))));
}
