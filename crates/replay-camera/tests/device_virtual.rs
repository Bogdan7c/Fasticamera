//! Виртуальное устройство и библиотека сцен на синтетических записях с разбираемыми описаниями камер.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

use camera_android::tags::{self, Tag};
use camera_contract::ids::{CameraId, LensFacing};
use camera_contract::raw_metadata::{BlobWriter, EntryType};
use raw_series::scene::synthetic::{SyntheticInputs, SyntheticScenePlan, write_synthetic_scene_with_inputs};
use raw_series::scene::{ConfigPart, SceneId, SceneStream};
use replay_camera::device::{DeviceProblem, PlanError, Substitution, VirtualDevice, VirtualDevicePlan};
use replay_camera::library::list_scenes;
use scene_inputs::SceneClosure;

/// Временная папка теста; удаляется при выходе.
struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        // Ошибку уборки временной папки показать некому, а тест уже решён.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root(label: &str) -> Root {
    let path = std::env::temp_dir().join(format!("device-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("временная папка");
    Root(path)
}

fn camera(id: &str) -> CameraId {
    CameraId::new(id).expect("имя камеры")
}

/// Описание камеры, которое принимает настоящий разбор: потоки RAW10 `size`, заданные фокусное и направление.
fn description(facing: u8, focal_mm: f32, size: (i32, i32)) -> Vec<u8> {
    let mut blob = Vec::new();
    let mut writer = BlobWriter::begin(&mut blob);
    let mut push = |tag: Tag, kind: EntryType, values: Vec<u8>| {
        let count = u32::try_from(values.len() / kind.element_bytes()).expect("мало значений");
        writer.push_entry(tag.code, kind, count, &values).expect("запись");
    };
    let ints = |values: &[i32]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    let floats = |values: &[f32]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    let (width, height) = size;
    push(tags::LENS_FACING, EntryType::Byte, vec![facing]);
    push(tags::HARDWARE_LEVEL, EntryType::Byte, vec![tags::HARDWARE_LEVEL_3]);
    push(
        tags::AVAILABLE_CAPABILITIES,
        EntryType::Byte,
        vec![tags::CAPABILITY_RAW],
    );
    push(tags::PIXEL_ARRAY_SIZE, EntryType::Int32, ints(&[width, height]));
    push(tags::ACTIVE_ARRAY_SIZE, EntryType::Int32, ints(&[0, 0, width, height]));
    push(tags::SENSOR_ORIENTATION, EntryType::Int32, ints(&[90]));
    push(tags::PHYSICAL_SIZE, EntryType::Float, floats(&[6.4, 4.8]));
    push(tags::AVAILABLE_FOCAL_LENGTHS, EntryType::Float, floats(&[focal_mm]));
    push(
        tags::STREAM_CONFIGURATIONS,
        EntryType::Int32,
        ints(&[
            tags::IMAGE_FORMAT_RAW10,
            width,
            height,
            tags::STREAM_CONFIGURATION_OUTPUT,
        ]),
    );
    push(
        tags::MIN_FRAME_DURATIONS,
        EntryType::Int64,
        [
            i64::from(tags::IMAGE_FORMAT_RAW10),
            i64::from(width),
            i64::from(height),
            16_666_667,
        ]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect(),
    );
    push(tags::COLOR_FILTER_ARRANGEMENT, EntryType::Byte, vec![tags::CFA_RGGB]);
    push(tags::BLACK_LEVEL_PATTERN, EntryType::Int32, ints(&[64; 4]));
    push(tags::WHITE_LEVEL, EntryType::Int32, ints(&[1023]));
    writer.finish();
    blob
}

/// Сцена «всё, что бывает» (камеры 2 → 3, вторая 1) с заданными описаниями.
fn write_scene(directory: &Path, name: &str, descriptions: Vec<(&'static str, Vec<u8>)>) {
    let mut plan = SyntheticScenePlan::everything(SceneId::new(name).expect("имя сцены"));
    plan.content.camera_descriptions = false;
    let inputs = SyntheticInputs {
        camera_descriptions: descriptions,
        configs: vec![(
            ConfigPart::LaunchConfig,
            r#"{"device":{"make":"OnePlus","model":"CPH2447"}}"#.to_owned(),
        )],
        journal: None,
    };
    write_synthetic_scene_with_inputs(directory, &plan, &inputs).expect("сцена пишется");
}

/// Синтетические кадры 16×8.
const SIZE: (i32, i32) = (16, 8);

fn all_described() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("1", description(tags::LENS_FACING_FRONT, 3.0, SIZE)),
        ("2", description(tags::LENS_FACING_BACK, 5.5, SIZE)),
        ("3", description(tags::LENS_FACING_BACK, 2.2, SIZE)),
        ("4", description(tags::LENS_FACING_BACK, 12.0, SIZE)),
    ]
}

fn catalog_ids(device: &VirtualDevice) -> Vec<&str> {
    device.catalog().iter().map(|camera| camera.id.as_str()).collect()
}

#[test]
fn one_scene_device_plays_each_camera_as_itself() {
    let root = root("single");
    write_scene(&root.0.join("a"), "a", all_described());
    let device = VirtualDevice::resolve(&VirtualDevicePlan::single(root.0.join("a"))).expect("устройство");

    assert_eq!(catalog_ids(&device), ["1", "2", "3", "4"]);
    for id in ["1", "2", "3"] {
        let binding = device.binding(&camera(id)).expect("камера снимала");
        assert_eq!(binding.source_camera.as_str(), id);
    }
    // Камера без сцены в каталоге есть, но открыть её нечем.
    assert!(device.binding(&camera("4")).is_none());
    let secondary = device.binding(&camera("1")).expect("вторая камера");
    assert_eq!(secondary.runs(SceneStream::Secondary).count(), 1);
    assert_eq!(secondary.runs(SceneStream::Main).count(), 0);
    let front = &device.catalog()[0].capabilities;
    assert_eq!(front.facing, LensFacing::Front);
    assert_eq!(front.optics.focal_lengths_mm, [3.0]);
    assert!(device.problems().is_empty(), "{:?}", device.problems());
}

#[test]
fn camera_without_description_is_named_and_left_out() {
    let root = root("undescribed");
    let mut descriptions = all_described();
    descriptions.retain(|(id, _)| *id == "2" || *id == "1");
    descriptions.push(("4", b"not a blob".to_vec()));
    write_scene(&root.0.join("a"), "a", descriptions);
    let device = VirtualDevice::resolve(&VirtualDevicePlan::single(root.0.join("a"))).expect("устройство");

    assert_eq!(catalog_ids(&device), ["1", "2"]);
    assert!(
        device
            .problems()
            .contains(&DeviceProblem::NoDescription { camera: camera("3") })
    );
    assert!(device.problems().iter().any(|problem| matches!(
        problem,
        DeviceProblem::DescriptionUnreadable { camera: broken, .. } if broken.as_str() == "4"
    )));
}

#[test]
fn substituted_camera_keeps_its_description_and_plays_the_other_scene() {
    let root = root("substitute");
    write_scene(&root.0.join("a"), "a", all_described());
    write_scene(&root.0.join("b"), "b", all_described());
    let mut plan = VirtualDevicePlan::single(root.0.join("a"));
    plan.cameras.insert(
        camera("4"),
        Substitution {
            scene: root.0.join("b"),
            camera: Some(camera("3")),
        },
    );
    let device = VirtualDevice::resolve(&plan).expect("устройство");

    let binding = device.binding(&camera("4")).expect("подложено");
    assert_eq!(binding.material.name().0.as_ref(), "b");
    assert_eq!(binding.source_camera, camera("3"));
    let own = &device.catalog()[3].capabilities;
    assert_eq!(own.optics.focal_lengths_mm, [12.0]);
    assert_eq!(device.name().0.as_ref(), "a");
}

#[test]
fn substitution_that_does_not_fit_leaves_the_camera_without_a_scene() {
    let root = root("misfit");
    let mut descriptions = all_described();
    // У камеры 2 нет потока размера сцены, поэтому чужую запись она принять не может.
    descriptions[1] = ("2", description(tags::LENS_FACING_BACK, 5.5, (32, 16)));
    write_scene(&root.0.join("a"), "a", descriptions);
    let mut plan = VirtualDevicePlan::single(root.0.join("a"));
    let from_a = |source: &str| Substitution {
        scene: root.0.join("a"),
        camera: Some(camera(source)),
    };
    plan.cameras.insert(camera("2"), from_a("3"));
    plan.cameras.insert(camera("4"), from_a("9"));
    let device = VirtualDevice::resolve(&plan).expect("устройство");

    assert!(device.binding(&camera("2")).is_none());
    assert!(device.problems().iter().any(|problem| matches!(
        problem,
        DeviceProblem::StreamNotInDescription {
            width: 16,
            height: 8,
            ..
        }
    )));
    assert!(device.problems().iter().any(|problem| matches!(
        problem,
        DeviceProblem::SourceCameraMissing { source_camera, .. } if source_camera == "9"
    )));
}

#[test]
fn plan_file_resolves_paths_from_its_folder_and_rejects_unknown_keys() {
    let root = root("plan");
    let file = root.0.join("virtual-device.json");
    std::fs::write(&file, r#"{"scene":"a","cameras":{"3":{"scene":"b","camera":"2"}}}"#).expect("план");
    let plan = VirtualDevicePlan::load(&file).expect("план читается");
    assert_eq!(plan.scene, root.0.join("a"));
    assert_eq!(plan.cameras[&camera("3")].scene, root.0.join("b"));

    std::fs::write(&file, r#"{"scene":"a","camera":{}}"#).expect("план");
    assert!(matches!(VirtualDevicePlan::load(&file), Err(PlanError::Parse { .. })));
    assert!(matches!(
        VirtualDevicePlan::load(&root.0.join("none.json")),
        Err(PlanError::Io { .. })
    ));
}

#[test]
fn library_lists_scenes_and_keeps_broken_ones_with_a_reason() {
    let root = root("library");
    write_scene(&root.0.join("good"), "good", all_described());
    std::fs::create_dir(root.0.join("broken")).expect("папка");
    std::fs::write(root.0.join("broken/series.json"), "{").expect("обломок");
    std::fs::write(root.0.join("notes.txt"), "не сцена").expect("файл");

    let entries = list_scenes(&root.0).expect("папка читается");
    assert_eq!(entries.len(), 2);
    assert!(entries[0].scene.as_ref().is_err_and(|reason| !reason.is_empty()));
    let card = entries[1].scene.as_ref().expect("сцена читается");
    assert_eq!(card.name.0.as_ref(), "good");
    let cameras: Vec<_> = card.cameras.iter().map(CameraId::as_str).collect();
    assert_eq!(cameras, ["1", "2", "3"]);
    assert_eq!(card.frame_rates.iter().copied().collect::<Vec<_>>(), [60]);
    assert_eq!((card.sizes[0].width, card.sizes[0].height), (16, 8));
    assert!(card.has_secondary && card.has_audio);
    assert_eq!(card.closure, SceneClosure::Closed);
    assert!(card.duration.as_millis() > 100, "{:?}", card.duration);
    assert!(card.frames > 20);
}
