//! Порча сцены по одному байту: проверка обязана найти её и назвать место, а не молча отдать кадры.
//!
//! Ожидания взяты из задания сессии sim-03 и документации модулей `scene::verify` и `scene::reader`, а не
//! из реализации: каждый тест портит файл руками и смотрит на отчёт `verify_scene` и ответы читателя.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use std::path::Path;

use damage_support::*;
use raw_series::scene::synthetic::SyntheticFrameLayout;
use raw_series::scene::{
    CameraLossBefore, GapKind, SceneItem, ScenePlace, SceneProblem, SceneReadError, SceneReader, SceneStream,
    SceneVerifyWarning, SceneWarning, check_recording, verify_scene,
};
use raw_series::{FrameIndex, GyroPolicy, Location};
use shell_contract::clock::BoottimeNanos;

// --- Кадр ------------------------------------------------------------------------------------------

#[test]
fn damaged_frame_byte_is_named_with_stream_frame_and_place_and_neighbours_stay_readable() {
    let scene = everything_scene("damage-frame");
    let record = frame_record_bytes();
    // Начало, середина и конец записи кадра; кадры из первого, внутреннего и последнего сегментов.
    let cases = [
        (SceneStream::Main, 0u64),
        (SceneStream::Main, 7),
        (SceneStream::Main, 18),
        (SceneStream::Main, 25),
        (SceneStream::Secondary, 5),
        (SceneStream::Secondary, 10),
    ];
    for (stream, frame) in cases {
        let site = site_of(&scene.path, stream, frame);
        for offset_in_frame in [0, record / 2, record - 1] {
            let path = scene.path.join(&site.frames_file);
            let position = site.within * record + offset_in_frame;
            flip_byte(&path, position, 0x5A);
            let report = verify(&scene.path);
            flip_byte(&path, position, 0x5A);

            assert!(!report.is_usable(), "{stream} кадр {frame}: сцена с порчей годна");
            assert_eq!(report.problems.len(), 1, "{stream} кадр {frame}: {:?}", report.problems);
            let SceneProblem::FrameDamaged {
                stream: found_stream,
                frame: found_frame,
                place,
                ..
            } = &report.problems[0]
            else {
                panic!("{stream} кадр {frame}: не порча кадра: {:?}", report.problems[0]);
            };
            assert_eq!((*found_stream, found_frame.0), (stream, frame));
            let expected_place = ScenePlace {
                file: site.frames_file.clone(),
                location: Location::Offset(site.within * record),
            };
            assert_eq!(place, &expected_place);
            assert_eq!(
                stream_report(&report, stream).first_damaged_frame,
                Some(FrameIndex(frame))
            );
            let other = if stream == SceneStream::Main {
                SceneStream::Secondary
            } else {
                SceneStream::Main
            };
            assert_eq!(stream_report(&report, other).first_damaged_frame, None);
        }
    }
}

#[test]
fn reader_refuses_only_the_damaged_frame_and_still_gives_exact_bytes_of_its_neighbours() {
    let scene = everything_scene("damage-reader");
    let site = site_of(&scene.path, SceneStream::Main, 8);
    flip_byte(
        &scene.path.join(&site.frames_file),
        site.within * frame_record_bytes() + 3,
        0x01,
    );
    let mut reader = SceneReader::open(&scene.path).expect("открыть");
    let layout = SyntheticFrameLayout::SMALL;
    let frames = scene.truth.frames_of(SceneStream::Main);
    for index in [7u64, 8, 9] {
        let frame = reader.frame(SceneStream::Main, FrameIndex(index)).expect("кадр");
        let mut bytes = vec![0u8; frame.bytes.length() as usize];
        let result = frame.bytes.read_into(&mut bytes);
        if index == 8 {
            let error = result.expect_err("порченый кадр не должен читаться");
            assert!(
                matches!(&error, SceneReadError::FrameDamaged { stream: SceneStream::Main, frame, .. } if frame.0 == 8),
                "{error:?}"
            );
        } else {
            result.expect("соседний кадр цел");
            let sequence = frames[index as usize].header.frame.sequence;
            assert_eq!(bytes, layout.frame_bytes(SceneStream::Main, sequence), "кадр {index}");
        }
    }
}

#[test]
fn two_damaged_frames_are_reported_in_order_and_the_smaller_one_is_named_first() {
    let scene = everything_scene("damage-two-frames");
    let record = frame_record_bytes();
    // Сначала портим поздний кадр, потом ранний: порядок порчи не должен влиять на ответ.
    for frame in [20u64, 8] {
        let site = site_of(&scene.path, SceneStream::Main, frame);
        flip_byte(&scene.path.join(&site.frames_file), site.within * record + 1, 0xFF);
    }
    let report = verify(&scene.path);
    assert_eq!(
        damaged_frames(&report),
        vec![(SceneStream::Main, 8), (SceneStream::Main, 20)]
    );
    assert_eq!(
        stream_report(&report, SceneStream::Main).first_damaged_frame,
        Some(FrameIndex(8))
    );
}

#[test]
fn truncated_frames_file_names_the_first_frame_that_lost_its_bytes() {
    let scene = everything_scene("damage-truncated-bin");
    let site = site_of(&scene.path, SceneStream::Main, 9);
    // Сегмент main-0001 держит кадры 6..11. Файл кончается посреди кадра 9.
    let keep = site.within * frame_record_bytes() + 10;
    truncate_to(&scene.path.join(&site.frames_file), keep);
    let report = verify(&scene.path);
    assert_eq!(
        damaged_frames(&report),
        vec![(SceneStream::Main, 9), (SceneStream::Main, 10), (SceneStream::Main, 11)]
    );
    assert_eq!(
        stream_report(&report, SceneStream::Main).first_damaged_frame,
        Some(FrameIndex(9))
    );
    assert!(!report.is_usable());
}

#[test]
fn truncated_index_names_the_first_missing_line_both_at_a_line_boundary_and_mid_line() {
    for cut_mid_line in [false, true] {
        let scene = everything_scene("damage-truncated-index");
        let site = site_of(&scene.path, SceneStream::Main, 9);
        let index = scene.path.join(&site.index_file);
        // Оставляем три целые строки (кадры 6, 7, 8); у второго варианта к ним прибавлена половина четвёртой.
        let (fourth_start, fourth_end) = line_span(&index, 4);
        truncate_to(
            &index,
            if cut_mid_line {
                (fourth_start + fourth_end) / 2
            } else {
                fourth_start
            },
        );
        let report = verify(&scene.path);
        assert!(!report.is_usable());
        assert_eq!(
            stream_report(&report, SceneStream::Main).first_damaged_frame,
            Some(FrameIndex(9)),
            "{cut_mid_line}"
        );
        let named = index_damaged_frames(&report);
        assert_eq!(
            named.first(),
            Some(&(SceneStream::Main, 9)),
            "{cut_mid_line}: {named:?}"
        );
        assert!(
            damaged_frames(&report).is_empty(),
            "кадры 6..8 целы: {:?}",
            report.problems
        );
    }
}

// --- Строка индекса ---------------------------------------------------------------------------------

#[test]
fn damaged_index_line_names_line_and_frame_even_when_json_still_parses_and_other_frames_are_checked() {
    // Кадры 6..11 лежат в main-0001. Цифра в каждом из полей строки кадра 8 меняется на другую цифру.
    for needle in [
        "\"index\":8",
        "\"sequence\":108",
        "\"frame_number\":1108",
        "\"offset\":384",
    ] {
        let scene = everything_scene("damage-index-line");
        let site = site_of(&scene.path, SceneStream::Main, 8);
        let index = scene.path.join(&site.index_file);
        let digit = position_of(&index, needle) + needle.len() as u64 - 1;
        flip_byte(&index, digit, 0x01);
        let (line_start, line_end) = line_span(&index, site.within + 1);
        let line = &read_bytes(&index)[line_start as usize..line_end as usize];
        assert!(
            serde_json::from_slice::<serde_json::Value>(line).is_ok(),
            "{needle}: строка перестала быть JSON"
        );
        // Кадр 10 из того же сегмента портим отдельно: проверка не должна остановиться на строке кадра 8.
        let other = site_of(&scene.path, SceneStream::Main, 10);
        flip_byte(
            &scene.path.join(&other.frames_file),
            other.within * frame_record_bytes() + 5,
            0x10,
        );

        let report = verify(&scene.path);
        let found = report.problems.iter().find_map(|problem| match problem {
            SceneProblem::FrameIndexDamaged {
                stream, frame, place, ..
            } => Some((*stream, *frame, place.clone())),
            _ => None,
        });
        let expected_place = ScenePlace {
            file: site.index_file.clone(),
            location: Location::Line(site.within + 1),
        };
        assert_eq!(
            found,
            Some((SceneStream::Main, FrameIndex(8), expected_place)),
            "{needle}"
        );
        assert_eq!(
            index_damaged_frames(&report).len(),
            1,
            "{needle}: целые строки названы порчей"
        );
        assert_eq!(damaged_frames(&report), vec![(SceneStream::Main, 10)], "{needle}");
        assert_eq!(
            stream_report(&report, SceneStream::Main).first_damaged_frame,
            Some(FrameIndex(8))
        );
        assert!(!report.is_usable());
    }
}

// --- Манифест ---------------------------------------------------------------------------------------

/// Сцена с испорченным манифестом не читается вовсе, и ответ называет манифест, а не версию.
fn assert_unreadable_manifest(scene: &Path, what: &str) {
    let errors = [
        SceneReader::open(scene).expect_err(what),
        verify_scene(scene).expect_err(what),
        check_recording(scene).expect_err(what),
    ];
    for error in errors {
        assert!(
            !matches!(error, SceneReadError::UnsupportedVersion { .. }),
            "{what}: назвали версию: {error}"
        );
        let text = error.to_string();
        assert!(
            text.contains("series.json"),
            "{what}: ошибка не называет манифест: {text}"
        );
        assert!(!text.contains("не поддерживается"), "{what}: ошибка про версию: {text}");
    }
}

#[test]
fn damaged_manifest_byte_makes_the_scene_unreadable_and_names_series_json_not_the_version() {
    let scene = everything_scene("damage-manifest");
    let manifest = scene.path.join("series.json");
    let length = file_len(&manifest);
    let named_places = [
        ("цифра версии", position_of(&manifest, "\"version\": 2") + 11),
        ("счётчик кадров", position_of(&manifest, "\"written\": 37") + 12),
        ("первая цифра печати", position_of(&manifest, "text_crc32c\":\"") + 14),
        (
            "последняя цифра печати",
            position_of(&manifest, "text_crc32c\":\"") + 21,
        ),
        ("название поля печати", position_of(&manifest, "text_crc32c") + 5),
        ("маркер формата", position_of(&manifest, "raw-series") + 2),
        ("первый байт", 0),
        ("последний байт", length - 1),
        ("середина", length / 2),
    ];
    for (what, position) in named_places {
        for mask in [0x01u8, 0x40, 0xFF] {
            flip_byte(&manifest, position, mask);
            assert_unreadable_manifest(&scene.path, &format!("{what}, маска {mask:#x}"));
            flip_byte(&manifest, position, mask);
        }
    }
    // Контроль: после всех откатов сцена снова цела.
    assert!(verify(&scene.path).is_usable());
}

// --- Остальные файлы ----------------------------------------------------------------------------------

#[test]
fn damaged_file_of_every_other_kind_is_named_with_its_place() {
    let scene = everything_scene("damage-files");
    let journal = scene.truth.journal_file_name.clone();
    let main_header = site_of(&scene.path, SceneStream::Main, 6).header_file;
    let secondary_header = site_of(&scene.path, SceneStream::Secondary, 5).header_file;
    for file in [
        main_header.as_str(),
        secondary_header.as_str(),
        "gyro.jsonl",
        "gravity.jsonl",
        "audio.jsonl",
        "audio.pcm",
        "config-app-settings.json",
        "config-device-profile-noise.json",
        journal.as_str(),
    ] {
        let path = scene.path.join(file);
        let position = file_len(&path) / 2;
        flip_byte(&path, position, 0x01);
        let report = verify(&scene.path);
        flip_byte(&path, position, 0x01);

        assert!(!report.is_usable(), "{file}: порча не замечена");
        let named: Vec<&SceneProblem> = report
            .problems
            .iter()
            .filter(|problem| problem_file(problem) == Some(file))
            .collect();
        assert!(
            !named.is_empty(),
            "{file}: ни одна находка не называет файл: {:?}",
            report.problems
        );
        let places: Vec<&Location> = named
            .iter()
            .filter_map(|problem| match problem {
                SceneProblem::FileDamaged { place, .. } | SceneProblem::Disagreement { place, .. } => {
                    Some(&place.location)
                }
                _ => None,
            })
            .collect();
        if matches!(file, "gyro.jsonl" | "gravity.jsonl" | "audio.jsonl") {
            // Построчный файл: названа и строка, в которой байт.
            let expected_line = line_number_at(&path, position);
            assert!(
                places.contains(&&Location::Line(expected_line)),
                "{file}: строка {expected_line} не названа: {places:?}"
            );
        }
        if file == "audio.pcm" {
            // Блок звука — 640 байт; назван его начальный байт.
            let block_start = position / 640 * 640;
            assert!(
                places.contains(&&Location::Offset(block_start)),
                "{file}: блок {block_start} не назван: {places:?}"
            );
        }
        if file == main_header {
            assert_eq!(
                stream_report(&report, SceneStream::Main).first_damaged_frame,
                Some(FrameIndex(6))
            );
        }
        if file == secondary_header {
            assert_eq!(
                stream_report(&report, SceneStream::Secondary).first_damaged_frame,
                Some(FrameIndex(4))
            );
        }
    }
    assert!(verify(&scene.path).is_usable(), "после отката сцена должна быть цела");
}

/// Файл убран из каталога на время проверки.
fn verify_without(scene: &EverythingScene, file: &str) -> Result<raw_series::scene::SceneVerifyReport, SceneReadError> {
    let aside = scene.dir.path().join("aside");
    std::fs::create_dir_all(&aside).expect("каталог для убранных файлов");
    std::fs::rename(scene.path.join(file), aside.join(file)).expect("убрать файл");
    let outcome = verify_scene(&scene.path);
    std::fs::rename(aside.join(file), scene.path.join(file)).expect("вернуть файл");
    outcome
}

/// Пропавший файл — проблема в отчёте (так сказано в описании модуля `scene::verify`), и она называет файл.
fn assert_vanished_file_is_a_named_problem(scene: &EverythingScene, file: &str) {
    match verify_without(scene, file) {
        Err(error) => panic!("{file}: проверка не дала отчёта, а отказала: {error}"),
        Ok(report) => {
            assert!(!report.is_usable(), "{file}: пропажа не замечена");
            assert!(
                report
                    .problems
                    .iter()
                    .any(|problem| problem_file(problem) == Some(file)),
                "{file}: ни одна находка не называет файл: {:?}",
                report.problems
            );
        }
    }
}

#[test]
fn vanished_segment_config_and_journal_files_are_named_problems() {
    let scene = everything_scene("damage-vanished");
    for file in file_names(&scene.path) {
        let is_sensor_or_audio = matches!(
            file.as_str(),
            "gyro.jsonl" | "gravity.jsonl" | "audio.jsonl" | "audio.pcm"
        );
        if file != "series.json" && !is_sensor_or_audio {
            assert_vanished_file_is_a_named_problem(&scene, &file);
        }
    }
    assert!(verify(&scene.path).is_usable());
}

#[test]
fn vanished_manifest_makes_the_scene_unreadable_and_names_it() {
    let scene = everything_scene("damage-vanished-manifest");
    let error = verify_without(&scene, "series.json").expect_err("без манифеста сцены нет");
    assert!(error.to_string().contains("series.json"), "{error}");
}

#[test]
fn vanished_sensor_and_audio_files_are_named_problems_not_a_refusal_to_check() {
    let scene = everything_scene("damage-vanished-sensors");
    for file in ["gyro.jsonl", "gravity.jsonl", "audio.jsonl", "audio.pcm"] {
        assert_vanished_file_is_a_named_problem(&scene, file);
    }
}

/// Кадры сцены с пропавшими датчиками и звуком читаются, а запрос к пропавшему файлу — ошибка с его именем:
/// «показаний нет» здесь было бы неправдой.
#[test]
fn scene_without_sensor_and_audio_files_gives_frames_and_refuses_their_queries() {
    let scene = everything_scene("damage-no-sensors");
    for file in ["gyro.jsonl", "gravity.jsonl", "audio.jsonl", "audio.pcm"] {
        std::fs::remove_file(scene.path.join(file)).expect("убрать файл");
    }
    let mut reader = SceneReader::open(&scene.path).expect("кадры целы, сцена открывается");
    let frame = reader.frame(SceneStream::Main, FrameIndex(3)).expect("кадр");
    assert!(frame.bytes.read_regions().is_ok());

    let (from, to) = (BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(i64::MAX));
    let audio = reader.audio().expect("дорожка у сцены была");
    let refusals = [
        ("gyro.jsonl", reader.gyro_between(from, to, GyroPolicy::default()).err()),
        ("gyro.jsonl", reader.gyro_lines().next().and_then(Result::err)),
        ("gravity.jsonl", reader.gravity_between(from, to).err()),
        ("gravity.jsonl", reader.gravity_lines().next().and_then(Result::err)),
        ("audio.jsonl", audio.lines().next().and_then(Result::err)),
    ];
    for (file, refusal) in refusals {
        assert!(
            matches!(&refusal, Some(SceneReadError::FileAbsent { name }) if name == file),
            "{file}: {refusal:?}"
        );
    }
    let named: Vec<&SceneWarning> = reader.warnings().iter().collect();
    assert_eq!(named.len(), 4, "каждый пропавший файл назван при открытии: {named:?}");
}

// --- Дыры -------------------------------------------------------------------------------------------

fn consecutive(sequences: &[u64]) -> Vec<ScriptedFrame> {
    // Метка кадра следует за его номером в камере: потерянный кадр оставляет дыру и в метках.
    sequences
        .iter()
        .enumerate()
        .map(|(position, sequence)| {
            let loss = if position == 0 {
                CameraLossBefore::NotJudged
            } else {
                CameraLossBefore::OnPace
            };
            ScriptedFrame::at_slot(*sequence, *sequence as i64, loss)
        })
        .collect()
}

#[test]
fn hole_in_sequence_numbers_without_a_name_is_an_unnamed_frame_loss_and_the_timeline_shows_the_gap() {
    for (sequences, hole_before, lost) in [
        (vec![0u64, 1, 2, 3, 4, 6, 7, 8, 9], 5u64, 1u64),
        (vec![0, 1, 2, 5, 6, 7, 8], 3, 2),
    ] {
        let dir = common::TestDir::new("damage-seq-hole");
        let path = dir.path().join("scene");
        let _ = write_scripted_main_scene(&path, "seq-hole", &consecutive(&sequences));
        let report = verify(&path);
        let losses: Vec<_> = report
            .problems
            .iter()
            .filter(|problem| matches!(problem, SceneProblem::UnnamedFrameLoss { .. }))
            .collect();
        assert_eq!(
            losses,
            vec![&SceneProblem::UnnamedFrameLoss {
                stream: SceneStream::Main,
                before: FrameIndex(hole_before),
                frames: lost
            }]
        );
        assert!(!report.is_usable());

        let reader = SceneReader::open(&path).expect("открыть");
        let gaps: Vec<_> = stream_timeline_items(&reader, SceneStream::Main)
            .into_iter()
            .filter_map(|item| match item {
                SceneItem::Gap(gap) => Some(gap),
                _ => None,
            })
            .collect();
        assert_eq!(gaps.len(), 1, "лента склеила соседей молча: {gaps:?}");
        assert_eq!(gaps[0].before, FrameIndex(hole_before));
        assert!(
            matches!(&gaps[0].kind, GapKind::RecorderLost { frames, .. } if *frames == lost),
            "{:?}",
            gaps[0].kind
        );
    }
}

#[test]
fn hole_in_timestamps_warns_unless_the_camera_loss_is_marked() {
    // Номера кадров идут подряд, метки пропускают один шаг перед кадром 5.
    let frames = |loss_at_hole: CameraLossBefore| -> Vec<ScriptedFrame> {
        (0..10u64)
            .map(|sequence| {
                let slot = sequence as i64 + i64::from(sequence >= 5);
                let loss = match sequence {
                    0 => CameraLossBefore::NotJudged,
                    5 => loss_at_hole,
                    _ => CameraLossBefore::OnPace,
                };
                ScriptedFrame::at_slot(sequence, slot, loss)
            })
            .collect()
    };
    let marked = CameraLossBefore::Lost {
        frames: 1.try_into().expect("1"),
    };

    let unmarked_dir = common::TestDir::new("damage-ts-hole");
    let unmarked_path = unmarked_dir.path().join("scene");
    let _ = write_scripted_main_scene(&unmarked_path, "ts-hole", &frames(CameraLossBefore::OnPace));
    let unmarked = verify(&unmarked_path);
    assert!(
        unmarked.warnings.contains(&SceneVerifyWarning::UnmarkedTimestampGaps {
            stream: SceneStream::Main,
            gaps: 1,
            first_before: FrameIndex(5),
        }),
        "{:?}",
        unmarked.warnings
    );
    assert!(
        unmarked.is_usable(),
        "дыра в метках — предупреждение, а не порча: {:?}",
        unmarked.problems
    );

    let marked_dir = common::TestDir::new("damage-ts-marked");
    let marked_path = marked_dir.path().join("scene");
    let _ = write_scripted_main_scene(&marked_path, "ts-marked", &frames(marked));
    let named = verify(&marked_path);
    assert!(
        !named
            .warnings
            .iter()
            .any(|warning| matches!(warning, SceneVerifyWarning::UnmarkedTimestampGaps { .. })),
        "помеченная дыра названа безымянной: {:?}",
        named.warnings
    );
    assert!(named.warnings.contains(&SceneVerifyWarning::CameraLostFrames {
        stream: SceneStream::Main,
        frames: 1
    }));
    assert!(named.is_usable());
    // Читатель отдаёт помеченную дыру, а не склеивает соседей.
    let reader = SceneReader::open(&marked_path).expect("открыть");
    let gap_kinds: Vec<GapKind> = stream_timeline_items(&reader, SceneStream::Main)
        .into_iter()
        .filter_map(|item| match item {
            SceneItem::Gap(gap) => Some(gap.kind),
            _ => None,
        })
        .collect();
    assert_eq!(gap_kinds, vec![GapKind::CameraLost { frames: 1 }]);
}

#[test]
fn extra_segment_in_the_directory_is_only_a_warning() {
    let scene = everything_scene("damage-unlisted");
    std::fs::copy(
        scene.path.join("main-0001.segment.json"),
        scene.path.join("main-0009.segment.json"),
    )
    .expect("копия");
    let report = verify(&scene.path);
    assert!(
        report.warnings.contains(&SceneVerifyWarning::UnlistedSegment {
            segment: "main-0009".to_owned()
        }),
        "{:?}",
        report.warnings
    );
    assert!(
        report.is_usable(),
        "лишний сегмент не должен делать сцену негодной: {:?}",
        report.problems
    );
}

// --- Систематически -----------------------------------------------------------------------------------

#[test]
fn truncating_any_file_of_the_synthetic_scene_makes_it_unfit() {
    let scene = everything_scene("damage-truncation");
    for file in file_names(&scene.path) {
        let path = scene.path.join(&file);
        let original = read_bytes(&path);
        for keep in [0, 1, original.len() / 2, original.len() - 1] {
            // Единственное исключение: завершающий перевод строки манифеста в печать не входит, читатель его
            // снимает сам, так что манифест без него — тот же манифест.
            let only_trailing_newline_lost =
                file == "series.json" && keep == original.len() - 1 && original.ends_with(b"\n");
            if only_trailing_newline_lost {
                continue;
            }
            truncate_to(&path, keep as u64);
            let outcome = verify_scene(&scene.path);
            std::fs::write(&path, &original).expect("вернуть файл");
            if let Ok(report) = outcome {
                assert!(!report.is_usable(), "{file}: обрезка до {keep} байт не замечена");
            }
        }
    }
    assert!(verify(&scene.path).is_usable());
}

#[test]
fn any_single_damaged_byte_in_any_file_of_the_synthetic_scene_makes_it_unfit() {
    let scene = everything_scene("damage-systematic");
    assert!(verify(&scene.path).is_usable(), "исходная сцена должна быть годна");
    let mut cases = 0usize;
    for file in file_names(&scene.path) {
        let path = scene.path.join(&file);
        let length = file_len(&path);
        let mut positions = vec![
            0,
            1,
            length / 8,
            length / 4,
            length / 2,
            length * 3 / 4,
            length - 2,
            length - 1,
        ];
        positions.sort_unstable();
        positions.dedup();
        for position in positions {
            for mask in [0x01u8, 0x80, 0xFF] {
                flip_byte(&path, position, mask);
                let outcome = verify_scene(&scene.path);
                flip_byte(&path, position, mask);
                cases += 1;
                if let Ok(report) = outcome {
                    assert!(
                        !report.is_usable(),
                        "{file}: байт {position}, маска {mask:#x}: порча не замечена"
                    );
                }
            }
        }
    }
    // Исключений нет: в синтетической сцене нет добивки нулями и нет файла без суммы или печати.
    assert!(cases > 500, "проверено всего {cases} случаев");
    assert!(verify(&scene.path).is_usable());
}
