//! Кадры порта на метках эталонов телефона (FR124), отдельным процессом, как их зовёт сверка: `play
//! --reference-frames like-scene` кладёт в папку прогона готовую картинку ровно тех кадров сцены, эталоны которых в
//! ней лежат, с ключами кадров сцены и тем же форматом.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::process::Command;

use fasticamera_desktop::test_dirs::ScratchDir;
use raw_series::reference::{
    ReferenceFrameInfo, ReferenceGamut, ReferenceKey, ReferencePixelFormat, ReferenceReader, ReferenceTransfer,
    ReferenceWriter,
};
use raw_series::scene::SceneStream;
use support::scenes::write_scene;
use support::{gpu_skip_allowed, gpu_turn};

const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");
/// Номера кадров сцены (по порядку), эталоны которых «сохранил телефон». Берётся середина: несколько первых кадров
/// материала и последние пошаговый прогон на экран не выводит, и эталона с них нет ни у кого.
const REFERENCED: [usize; 3] = [10, 17, 30];

#[test]
fn the_port_saves_the_pictures_of_exactly_the_scene_frames_the_phone_saved() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("reference-dump").expect("папка");
    let scene = scratch.path().join("scene");
    let truth = write_scene(&scene, "reference-dump", 45);
    let keys: Vec<ReferenceKey> = truth
        .frames
        .iter()
        .filter(|frame| frame.stream == SceneStream::Main)
        .map(|frame| ReferenceKey {
            sequence: frame.header.frame.sequence.0,
            sensor_ns: frame.header.frame.sensor_timestamp.as_nanos(),
        })
        .collect();
    let referenced: Vec<ReferenceKey> = REFERENCED.iter().map(|index| keys[*index]).collect();
    // Картинка телефона для прогона не важна: порт берёт из эталонов только метки.
    let mut phone = ReferenceWriter::create(&scene, u64::MAX).unwrap();
    for key in &referenced {
        let info = ReferenceFrameInfo {
            key: *key,
            width: 2,
            height: 1,
            format: ReferencePixelFormat::A2b10g10r10Unorm,
            gamut: ReferenceGamut::Srgb,
            transfer: ReferenceTransfer::Sdr,
        };
        phone.write_frame(info, &[0; 8]).unwrap();
    }
    drop(phone);

    let run_dir = scratch.path().join("run");
    let output = Command::new(TOOL)
        .args(["play", "--scene"])
        .arg(&scene)
        .args([
            "--record",
            "scene",
            "--actions",
            "none",
            "--reference-frames",
            "like-scene",
            "--run-dir",
        ])
        .arg(&run_dir)
        .output()
        .expect("инструмент запускается");
    let errors = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && errors.contains("видеокарта не поднялась") && gpu_skip_allowed()
    {
        eprintln!("ПРОПУСК: нет GPU");
        return;
    }
    assert!(output.status.success(), "{errors}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).expect("итог — JSON");
    assert_eq!(
        summary["reference_frames"],
        serde_json::json!({"in_scene": 3, "written": 3, "missing": []}),
        "{errors}"
    );

    let port = ReferenceReader::open(&run_dir).unwrap().expect("кадры прогона есть");
    let saved: Vec<ReferenceKey> = port.frames().iter().map(|frame| frame.info.key).collect();
    assert_eq!(saved, referenced, "ровно кадры сцены, с их ключами");
    let pictures: Vec<Vec<u8>> = port
        .frames()
        .iter()
        .map(|frame| port.read_pixels(frame).unwrap())
        .collect();
    for (frame, picture) in port.frames().iter().zip(&pictures) {
        assert!(frame.info.width >= 1920, "это картинка файла видео: {:?}", frame.info);
        assert_eq!(picture.len() as u64, frame.info.byte_length());
        assert!(picture.iter().any(|byte| *byte != picture[0]), "картинка не пустая");
    }
    assert_ne!(pictures[0], pictures[2], "разные кадры сцены дают разные картинки");
}
