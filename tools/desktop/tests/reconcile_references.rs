//! Картинки в сверке (FR124), целиком процессами: «эталоны телефона» получены из картинок самого порта, в одном из них
//! подложен шум — `reconcile` играет сцену заново, снимает те же кадры и обязан назвать именно этот кадр. Чужой цвет —
//! «сверить нельзя», а не «разошлось»; сцена без эталонов — «нечем сверять».

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::path::Path;
use std::process::{Command, Output};

use fasticamera_desktop::test_dirs::ScratchDir;
use raw_series::reference::{
    REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME, ReferenceFrameInfo, ReferenceGamut, ReferenceKey,
    ReferencePixelFormat, ReferenceReader, ReferenceTransfer, ReferenceWriter,
};
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::SyntheticAct;
use serde_json::Value;
use support::scenes::{SceneSpec, write_scene_from};
use support::{gpu_skip_allowed, gpu_turn};

const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");
/// Кадры эталонов по порядку в сцене: один в разгоне, три полезных.
const REFERENCED: [usize; 4] = [3, 12, 20, 30];
/// В какой эталон подложен шум.
const NOISY: usize = 20;

fn tool(args: &[&str]) -> Output {
    Command::new(TOOL).args(args).output().expect("инструмент запускается")
}

/// Заменяет эталоны сцены на `frames`.
fn write_references(scene: &Path, frames: &[(ReferenceFrameInfo, Vec<u8>)]) {
    for name in [REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME] {
        let path = scene.join(name);
        if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
    let mut writer = ReferenceWriter::create(scene, u64::MAX).unwrap();
    for (info, pixels) in frames {
        writer.write_frame(*info, pixels).unwrap();
    }
}

fn read_references(directory: &Path) -> Vec<(ReferenceFrameInfo, Vec<u8>)> {
    let reader = ReferenceReader::open(directory).unwrap().expect("эталоны есть");
    reader
        .frames()
        .iter()
        .map(|entry| (entry.info, reader.read_pixels(entry).unwrap()))
        .collect()
}

/// Шум ±12 кодов в шахматном порядке по красному: средние по картинке не меняются, мелкая текстура и точки — да.
fn add_noise(pixels: &mut [u8], width: u32) {
    for (index, word) in pixels.chunks_exact_mut(4).enumerate() {
        let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        let red = value & 0x3ff;
        let up = (index / width as usize + index % width as usize).is_multiple_of(2);
        let noisy = if up {
            (red + 12).min(1023)
        } else {
            red.saturating_sub(12)
        };
        word.copy_from_slice(&((value & !0x3ff) | noisy).to_le_bytes());
    }
}

fn reconcile(args: &[&str]) -> Value {
    let output = tool(args);
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)))
}

/// Статус эталона кадра `frame` и что у него вышло за допуск.
fn status(report: &Value, frame: usize) -> (String, usize) {
    let found = report["reference_frames"]["frames"]
        .as_array()
        .expect("эталоны в отчёте")
        .iter()
        .find(|one| one["frame"] == frame)
        .unwrap_or_else(|| panic!("кадра {frame} нет: {report:#}"));
    (
        found["status"].as_str().unwrap().to_owned(),
        found["exceeded"].as_array().map_or(0, Vec::len),
    )
}

#[test]
fn a_planted_difference_in_one_reference_is_found_and_named_by_its_frame() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("reconcile-references").expect("папка");
    let scene = scratch.path().join("scene");
    let spec = SceneSpec {
        journal: Some("{\"k\":\"header\",\"schema\":3}\n".to_owned()),
        ..SceneSpec::acts(vec![
            SyntheticAct::Frames(8),
            SyntheticAct::EndWarmUp,
            SyntheticAct::Frames(32),
        ])
    };
    let truth = write_scene_from(&scene, "reconcile-references", spec);
    let keys: Vec<ReferenceKey> = truth
        .frames
        .iter()
        .filter(|frame| frame.stream == SceneStream::Main)
        .map(|frame| ReferenceKey {
            sequence: frame.header.frame.sequence.0,
            sensor_ns: frame.header.frame.sensor_timestamp.as_nanos(),
        })
        .collect();
    // Сначала — только метки: по ним порт снимает свои картинки, которые станут «телефонными».
    let placeholders: Vec<(ReferenceFrameInfo, Vec<u8>)> = REFERENCED
        .iter()
        .map(|index| {
            let info = ReferenceFrameInfo {
                key: keys[*index],
                width: 2,
                height: 1,
                format: ReferencePixelFormat::A2b10g10r10Unorm,
                gamut: ReferenceGamut::Srgb,
                transfer: ReferenceTransfer::Sdr,
            };
            (info, vec![0; 8])
        })
        .collect();
    write_references(&scene, &placeholders);
    let (first, second) = (scratch.path().join("first"), scratch.path().join("second"));
    let scene_text = scene.to_str().unwrap();
    let played = tool(&[
        "play",
        "--scene",
        scene_text,
        "--record",
        "scene",
        "--reference-frames",
        "like-scene",
        "--run-dir",
        first.to_str().unwrap(),
    ]);
    let errors = String::from_utf8_lossy(&played.stderr);
    if !played.status.success() && errors.contains("видеокарта не поднялась") && gpu_skip_allowed()
    {
        eprintln!("ПРОПУСК: нет GPU");
        return;
    }
    assert!(played.status.success(), "{errors}");

    let mut phone = read_references(&first);
    let noisy = phone
        .iter_mut()
        .find(|(info, _)| info.key == keys[NOISY])
        .expect("порт снял этот кадр");
    let width = noisy.0.width;
    add_noise(&mut noisy.1, width);
    // Эталон разгона у телефона есть всегда, снял ли порт свой — неважно: в вердикт он не входит.
    if phone.iter().all(|(info, _)| info.key != keys[REFERENCED[0]]) {
        phone.insert(0, placeholders[0].clone());
    }
    write_references(&scene, &phone);

    // Флаг эталонов не назван: сверка просит картинки сама.
    // Темп «как на телефоне» синтетической сцене повторить нечем: ровный.
    let report = reconcile(&[
        "reconcile",
        "--scene",
        scene_text,
        "--tempo",
        "even",
        "--run-dir",
        second.to_str().unwrap(),
    ]);
    let section = &report["reference_frames"];
    assert_eq!(section["kind"], "diverged", "{report:#}");
    assert_eq!(report["outcome"], "diverged");
    assert_eq!(
        (&section["compared"], &section["diverged"]),
        (&3.into(), &1.into()),
        "{section:#}"
    );
    // Кадр 3 — разгон: в вердикт не входит.
    assert_eq!(status(&report, 3), ("outside".to_owned(), 0), "{section:#}");
    assert_eq!(status(&report, 12), ("compared".to_owned(), 0), "{section:#}");
    assert_eq!(status(&report, 30), ("compared".to_owned(), 0), "{section:#}");
    let (noisy_status, exceeded) = status(&report, NOISY);
    assert_eq!(noisy_status, "compared");
    assert!(exceeded >= 2, "и средняя разница, и мелкая текстура: {section:#}");
    assert!(section["worst"]["p999_code"].as_u64().unwrap() >= 12);

    // Телефон считал в другом цвете: сравнивать нечем — это не расхождение.
    let other_color: Vec<_> = read_references(&second)
        .into_iter()
        .map(|(info, pixels)| {
            let info = ReferenceFrameInfo {
                gamut: ReferenceGamut::DisplayP3,
                ..info
            };
            (info, pixels)
        })
        .collect();
    write_references(&scene, &other_color);
    let ready = ["reconcile", "--scene", scene_text, "--run", second.to_str().unwrap()];
    let report = reconcile(&ready);
    assert_eq!(report["reference_frames"]["kind"], "incomparable", "{report:#}");
    assert_eq!(report["reference_frames"]["diverged"], 0);

    // Эталоны в сцене есть, а у прогона их нет: не «нечем сверять», а «частично».
    for name in [REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME] {
        std::fs::remove_file(second.join(name)).unwrap();
    }
    let report = reconcile(&ready);
    assert_eq!(report["reference_frames"]["kind"], "partial", "{report:#}");
    assert_eq!(report["reference_frames"]["port_missing"], 3);
    assert!(
        report["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["what"] == "кадры-эталоны" && gap["count"] == 3 && gap["first_frame"] == 12),
        "{report:#}"
    );

    write_references(&scene, &[]);
    for name in [REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME] {
        std::fs::remove_file(scene.join(name)).unwrap();
    }
    assert_eq!(reconcile(&ready)["reference_frames"]["kind"], "nothing_to_compare");
}
