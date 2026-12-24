//! Выгрузка кадров без потерь, отдельным процессом, как её зовёт агент: выгружен ровно тот кадр, что ушёл в кодер,
//! под номером кадра сцены, и сам прогон от выгрузки не меняется.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use raw_series::scene::synthetic::SyntheticAct;
use serde_json::{Value, json};
use support::gpu_turn;
use support::stepped::{Run, Scene, assert_same, stamp};

/// Выгруженные кадры по номерам.
fn exported(run: &Run) -> BTreeMap<u64, Value> {
    run.lines("frames/frames.jsonl")
        .into_iter()
        .map(|line| (line["frame"].as_u64().unwrap(), line))
        .collect()
}

/// Имена файлов в папке выгрузки.
fn files(run: &Run) -> BTreeSet<String> {
    std::fs::read_dir(run.directory.join("frames"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// Метка сенсора (часы прогона) каждого кадра сцены, названного меткой сцены.
fn sensor_of_scene(run: &Run) -> BTreeMap<i64, i64> {
    run.material()
        .into_iter()
        .map(|(pc_ns, scene_ns)| (scene_ns, pc_ns))
        .collect()
}

/// PNG: цвет cICP и коды RGB по 16 бит.
fn read_png16(path: &Path) -> (Option<[u8; 4]>, Vec<u16>) {
    let mut reader = png::Decoder::new(BufReader::new(File::open(path).unwrap()))
        .read_info()
        .unwrap();
    assert_eq!(
        reader.output_color_type(),
        (png::ColorType::Rgb, png::BitDepth::Sixteen)
    );
    let cicp = reader.info().coding_independent_code_points.map(|code| {
        [
            code.color_primaries,
            code.transfer_function,
            code.matrix_coefficients,
            u8::from(code.is_video_full_range_image),
        ]
    });
    assert!(reader.info().srgb.is_none(), "чанк sRGB был бы неправдой для P3");
    let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut bytes).unwrap();
    let codes = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes(*pair))
        .collect();
    (cicp, codes)
}

#[test]
fn the_exported_frames_are_the_ones_the_encoder_got_and_the_run_does_not_change() {
    let _turn = gpu_turn();
    let scene = Scene::write("export-frames", vec![SyntheticAct::Frames(50)], record_journal(&[]));
    let Some(plain) = scene.play("plain", &[]) else { return };
    let run = scene
        .play("export", &["--export-frames", "20..22,30", "--export-time", "0.6667"])
        .unwrap();
    assert_same(&plain.directory, &run.directory);
    assert_eq!(
        plain.lines("video-sums.jsonl"),
        run.lines("video-sums.jsonl"),
        "суммы кадров те же"
    );

    // 0.6667 с при 60 к/с — кадр 40.
    let frames = exported(&run);
    assert_eq!(frames.keys().copied().collect::<Vec<_>>(), [20, 21, 22, 30, 40]);
    let report = &run.summary["frame_export"];
    assert_eq!(
        (report["requested"].as_u64(), report["exported"].as_u64()),
        (Some(5), Some(5)),
        "{report}"
    );
    assert_eq!(report["missing"], json!([]));
    assert!(plain.summary["frame_export"].is_null());
    let mut expected: BTreeSet<String> = [20, 21, 22, 30, 40]
        .iter()
        .flat_map(|frame| [format!("{frame:06}.png"), format!("{frame:06}.raw")])
        .collect();
    expected.insert("frames.jsonl".to_owned());
    assert_eq!(files(&run), expected, "кандидаты за собой убраны");

    let sums = run.lines("video-sums.jsonl");
    let mut pictures = BTreeSet::new();
    for (&frame, line) in &frames {
        // Номер кадра — кадр сцены с этой меткой, а его сумма — строка `video-sums` с меткой сенсора этого кадра.
        assert_eq!(line["scene_ns"], stamp(i64::try_from(frame).unwrap()), "{line}");
        let sensor_ns = sensor_of_scene(&run)[&line["scene_ns"].as_i64().unwrap()];
        let sum = sums
            .iter()
            .find(|sum| sum["pts_ns"] == sensor_ns)
            .expect("кадр есть в суммах: без пауз метка файла равна метке сенсора");
        assert_eq!((&sum["sum"], &sum["seq"]), (&line["crc32c"], &line["seq"]), "{line}");
        let raw = std::fs::read(run.directory.join("frames").join(line["raw"].as_str().unwrap())).unwrap();
        assert_eq!(
            u64::from(raw_series::crc32c::crc32c(&raw)),
            sum["sum"].as_u64().unwrap()
        );
        let (width, height) = (line["width"].as_u64().unwrap(), line["height"].as_u64().unwrap());
        assert_eq!(raw.len() as u64, width * height * 4);

        // PNG обратно даёт те же коды, что в сыром дампе.
        let (cicp, codes) = read_png16(&run.directory.join("frames").join(line["png"].as_str().unwrap()));
        assert_eq!(line["format"], "Rgba8");
        assert_eq!(codes.len() as u64, width * height * 3);
        let back: Vec<u8> = codes.iter().map(|code| u8::try_from(code / 257).unwrap()).collect();
        let original: Vec<u8> = raw.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        assert!(back == original, "кадр {frame}: коды PNG не те");
        assert!(codes.iter().all(|code| code % 257 == 0));
        assert_eq!(line["color"]["recording_profile"], "sdr8_rec709");
        let primaries = if line["color"]["primaries"] == "display_p3" {
            12
        } else {
            1
        };
        assert_eq!(cicp, Some([primaries, 13, 0, 1]), "{line}");
        pictures.insert(raw_series::crc32c::crc32c(&raw));
    }
    assert_eq!(pictures.len(), 5, "разные кадры сцены — разные картинки");

    // «Всё»: выгружена каждая картинка, что получил кодер, включая хвост, дошедший после конца материала.
    let all = scene
        .play("all", &["--export-frames", "all", "--export-format", "raw"])
        .unwrap();
    let sent: BTreeSet<u64> = all
        .lines("video-sums.jsonl")
        .iter()
        .map(|sum| sum["sum"].as_u64().unwrap())
        .collect();
    let saved: BTreeSet<u64> = exported(&all)
        .values()
        .map(|line| line["crc32c"].as_u64().unwrap())
        .collect();
    assert_eq!(saved, sent);
    assert!(saved.len() > 40, "{}", saved.len());
    assert!(all.summary["frame_export"]["requested"].is_null(), "{}", all.summary);
}

/// Журнал сцены: действия записи после названных кадров.
fn record_journal(acts: &[(i64, &str)]) -> String {
    let mut lines = vec![json!({"k": "header", "schema": 3})];
    for (n, (after_frame, action)) in acts.iter().enumerate() {
        let sensor_ns = stamp(*after_frame);
        lines.push(json!({
            "t": sensor_ns, "n": n + 1, "k": "action", "action": action, "after": {"sensor_ns": sensor_ns}
        }));
    }
    lines.iter().map(|line| format!("{line}\n")).collect()
}

#[test]
fn numbers_stay_right_across_a_pause_and_frames_outside_the_recording_are_named() {
    let _turn = gpu_turn();
    let journal = record_journal(&[
        (10, "record_start"),
        (30, "record_pause"),
        (60, "record_resume"),
        (90, "record_stop"),
    ]);
    let scene = Scene::write("export-pause", vec![SyntheticAct::Frames(110)], journal);
    let directory = scene.scratch.path().join("run");
    let output = scene
        .tool("play", &["--record", "scene", "--export-format", "raw"])
        .args(["--export-frames", "2,20,45,75,105"])
        .arg("--run-dir")
        .arg(&directory)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    if errors.contains("видеокарта не поднялась") && support::gpu_skip_allowed() {
        return;
    }
    assert_eq!(output.status.code(), Some(1), "названные кадры не все: {errors}");
    let run = Run {
        summary: serde_json::from_slice(&output.stdout).expect("итог — JSON"),
        directory,
    };
    let frames = exported(&run);
    let report = &run.summary["frame_export"];
    assert_eq!(frames.keys().copied().collect::<Vec<_>>(), [20, 75], "{report}");
    let missing: Vec<(u64, &str)> = report["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| (frame["frame"].as_u64().unwrap(), frame["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(
        missing,
        [
            (2, "not_given_to_encoder"),
            (45, "not_given_to_encoder"),
            (105, "not_given_to_encoder")
        ],
        "{report}"
    );
    assert!(files(&run).iter().all(|name| !name.ends_with(".png")));

    let sensors = sensor_of_scene(&run);
    let before = &frames[&20];
    let after = &frames[&75];
    for (number, line) in [(20, before), (75, after)] {
        assert_eq!(line["scene_ns"], stamp(number));
    }
    // До паузы метка файла равна метке сенсора, после — меньше на паузу: номер всё равно верный.
    assert_eq!(before["pts_ns"].as_i64(), Some(sensors[&stamp(20)]));
    let shift = sensors[&stamp(75)] - after["pts_ns"].as_i64().unwrap();
    assert!(shift > 400_000_000, "пауза в 30 кадров вычтена из метки: {shift}");
    let sums = run.lines("video-sums.jsonl");
    for line in frames.values() {
        let sum = sums.iter().find(|sum| sum["pts_ns"] == line["pts_ns"]).unwrap();
        assert_eq!(sum["sum"], line["crc32c"]);
    }
}

#[test]
fn a_request_the_scene_cannot_satisfy_fails_before_the_run() {
    let scene = Scene::write("export-refused", vec![SyntheticAct::Frames(20)], record_journal(&[]));
    for (extra, message) in [
        (vec!["--export-frames", "99"], "в материале нет"),
        (
            vec!["--record", "scene", "--actions", "none", "--export-frames", "1"],
            "запись видео в прогоне не включится",
        ),
    ] {
        let output = scene
            .tool("play", &extra)
            .arg("--run-dir")
            .arg(scene.scratch.path().join(message))
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && errors.contains(message), "{errors}");
    }
}
