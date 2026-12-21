//! Входы журнала сцены: чтение, порядок по `n`, размещение среди кадров, устойчивость к испорченным решениям.
//! Журнал пишет настоящая служба журнала, сцену — настоящий писатель формата.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use frame_journal::input_reader::JournalInput;
use frame_journal::record::{InputCause, InputKind};
use scene_inputs::{
    FrameKeySource, FramePhase, InputPlacement, JournalInputsState, PlacedInput, SceneInputs, SceneStream, SealCheck,
    SequenceCheck, WarmUpBoundary,
};
use support::journal::{
    EV_ANCHOR_TO_ABSENT_FRAME, EV_ANCHOR_WITH_WRONG_SEQUENCE, EV_ANCHOR_WITHOUT_SEQUENCE, EV_BEFORE_ANY_FRAME,
    EV_OWNER_LAGS_ONE_FRAME, EV_REPEATED_AT_FILE_START, WRONG_SEQUENCE, record_scene_journal,
};
use support::{SceneFinish, TestDir, frame_time, sequence_of, write_scene};

/// Пишет закрытую сцену с журналом `journal_text` и открывает её для порта.
fn open_closed_scene(label: &str, journal_text: &str) -> (TestDir, SceneInputs) {
    let dir = TestDir::new(label);
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::ClosedWithJournal(journal_text));
    let inputs = SceneInputs::open(&scene).expect("сцена открывается");
    (dir, inputs)
}

fn available(inputs: &SceneInputs) -> &scene_inputs::AvailableInputs {
    match inputs.journal() {
        JournalInputsState::Available(available) => available,
        other => panic!("ждали входы журнала, получили {other:?}"),
    }
}

/// Проба `ExposureBias` с заданным `ev` среди размещённых входов.
fn probe(placed: &[PlacedInput], ev: f32) -> &PlacedInput {
    placed
        .iter()
        .find(|input| matches!(&input.line.input, JournalInput::ExposureBias(action) if action.body.ev == ev))
        .unwrap_or_else(|| panic!("пробы ev={ev} среди входов нет"))
}

/// Кадр, на который встала запись: индекс в потоке, фаза, откуда ключ и сверка номера.
fn on_main_frame(placement: &InputPlacement) -> (u64, u64, FramePhase, FrameKeySource, SequenceCheck) {
    match placement {
        InputPlacement::OnFrame {
            frame,
            key_source,
            sequence_check,
        } => {
            assert_eq!(frame.stream, SceneStream::Main);
            (
                frame.index.0,
                frame.sequence.0,
                frame.phase,
                *key_source,
                *sequence_check,
            )
        }
        other => panic!("ждали привязку к кадру, получили {other:?}"),
    }
}

#[test]
fn inputs_are_read_in_emission_order_and_every_one_has_its_place_among_frames() {
    let work = TestDir::new("journal-source");
    let text = record_scene_journal(work.path());
    let (_dir, inputs) = open_closed_scene("clean", &text);

    let journal = available(&inputs);
    assert_eq!(journal.schema, 3);
    assert_eq!(
        journal.file_check,
        SealCheck::Verified,
        "журнал закрытой сцены сверен с печатью"
    );
    assert!(
        journal.ordinal_gaps.is_empty(),
        "ничего не потеряно: {:?}",
        journal.ordinal_gaps
    );
    assert_eq!(journal.unreadable_lines, 0);
    assert!(!journal.truncated_tail);
    assert!(
        journal.lines.windows(2).all(|pair| pair[0].n < pair[1].n),
        "входы идут по возрастанию n"
    );

    // Порядок входов — порядок, в котором их отдавали владельцы (проба до кадров, предыстория, затем кадры сцены).
    let kinds: Vec<InputKind> = journal.lines.iter().map(|line| line.input.kind()).collect();
    let frame = InputKind::CameraFrame;
    let probe_kind = InputKind::ExposureBias;
    assert_eq!(
        kinds,
        [
            probe_kind,
            frame,
            InputKind::ThermalChanged, // до сцены
            frame,
            frame,
            frame,
            InputKind::RecordStart, // кадры 0–2
            frame,
            InputKind::SettingsChange, // кадр 3
            frame,
            frame,
            probe_kind, // кадры 4, 5 и проба после 5
            frame,
            InputKind::SettingsState, // кадр 6
            frame,
            probe_kind, // кадр 7
            frame,
            InputKind::SensorDelivery, // кадр 8
            frame,
            probe_kind,
            probe_kind,
            probe_kind, // кадр 9 и три пробы после него
        ]
    );

    // Решения конвейера (`video_step`) в входы не попали: десять шагов записаны, ни одного не прочитано.
    assert!(text.matches(r#""k":"video_step""#).count() >= 10);
    assert_eq!(
        journal
            .lines
            .iter()
            .filter(|line| line.input.kind() == InputKind::CameraFrame)
            .count(),
        11,
        "десять кадров сцены и один кадр предыстории"
    );
    let counts = journal.counts_by_kind();
    assert_eq!(counts.get("camera_frame"), Some(&11));
    assert_eq!(counts.get("exposure_bias"), Some(&6), "шесть проб ExposureBias");
    assert_eq!(counts.get("record_start"), Some(&1));
    assert_eq!(counts.get("settings_change"), Some(&1));
    assert_eq!(counts.get("settings_state"), Some(&1));
    assert_eq!(counts.get("sensor_delivery"), Some(&1));
    assert_eq!(counts.get("thermal_changed"), Some(&1));
    assert_eq!(counts.get("video_step"), None, "решения читателем не отданы");
    assert_eq!(counts.values().sum::<u64>(), journal.lines.len() as u64);

    let placed = inputs.placed_inputs().expect("входы размещаются");
    assert_eq!(placed.len(), journal.lines.len());
    assert_eq!(
        placed.iter().map(|input| input.line.n).collect::<Vec<_>>(),
        journal.lines.iter().map(|line| line.n).collect::<Vec<_>>(),
        "размещение сохраняет порядок n"
    );

    // Проба до первого прихода кадра: ни `after`, ни кадра перед собой.
    assert_eq!(
        probe(&placed, EV_BEFORE_ANY_FRAME).placement,
        InputPlacement::BeforeFirstFrame
    );
}

#[test]
fn owner_anchor_wins_over_order_and_order_gives_the_preceding_camera_frame() {
    let work = TestDir::new("journal-source-place");
    let text = record_scene_journal(work.path());
    let (_dir, inputs) = open_closed_scene("place", &text);
    let placed = inputs.placed_inputs().expect("входы размещаются");

    // Владелец назвал кадр 4, а принята проба после прихода кадра 5: место — кадр владельца, не кадр по порядку.
    let lagging = probe(&placed, EV_OWNER_LAGS_ONE_FRAME);
    assert_eq!(
        on_main_frame(&lagging.placement),
        (
            4,
            sequence_of(4),
            FramePhase::Useful,
            FrameKeySource::OwnersAnchor,
            SequenceCheck::Agrees
        ),
        "кадр 4 — первый кадр полезной части: разгон кончился на нём"
    );

    // Действие с `after` на кадре в разгоне.
    let record_start = placed
        .iter()
        .find(|input| input.line.input.kind() == InputKind::RecordStart)
        .expect("record_start есть");
    assert_eq!(
        on_main_frame(&record_start.placement),
        (
            2,
            sequence_of(2),
            FramePhase::WarmUp,
            FrameKeySource::OwnersAnchor,
            SequenceCheck::Agrees
        )
    );

    // Настройка без `after`: место по `n` — после прихода кадра 3, и этот приход назван в ответе.
    let settings = placed
        .iter()
        .find(|input| input.line.input.kind() == InputKind::SettingsChange)
        .expect("settings_change есть");
    let (index, sequence, phase, source, _) = on_main_frame(&settings.placement);
    assert_eq!((index, sequence, phase), (3, sequence_of(3), FramePhase::WarmUp));
    let preceding_frame_n = placed
        .iter()
        .find(|input| matches!(&input.line.input, JournalInput::CameraFrame(frame) if frame.seq == sequence_of(3)))
        .expect("приход кадра 3")
        .line
        .n;
    assert_eq!(
        source,
        FrameKeySource::PrecedingCameraFrame {
            camera_frame_n: preceding_frame_n
        }
    );
    assert!(preceding_frame_n < settings.line.n);

    // Приход кадра и доставка датчиков — записи про сам кадр.
    let delivery = placed
        .iter()
        .find(|input| input.line.input.kind() == InputKind::SensorDelivery)
        .expect("sensor_delivery есть");
    assert_eq!(
        on_main_frame(&delivery.placement),
        (
            8,
            sequence_of(8),
            FramePhase::Useful,
            FrameKeySource::RecordItself,
            SequenceCheck::Agrees
        )
    );

    // Состояние в силе, повторённое в начале файла, помечено причиной и стоит на своём кадре.
    let repeated = probe(&placed, EV_REPEATED_AT_FILE_START);
    assert_eq!(cause_of_placed(repeated), InputCause::JournalFileStart);
    assert_eq!(on_main_frame(&repeated.placement).0, 7);
    let state = placed
        .iter()
        .find(|input| input.line.input.kind() == InputKind::SettingsState)
        .expect("settings_state есть");
    assert_eq!(cause_of_placed(state), InputCause::JournalFileStart);
    assert_eq!(on_main_frame(&state.placement).0, 6);
}

fn cause_of_placed(input: &PlacedInput) -> InputCause {
    scene_inputs::cause_of(&input.line.input)
}

#[test]
fn a_key_past_the_last_frame_is_named_with_its_key_not_replaced_by_a_neighbour() {
    let work = TestDir::new("journal-source-absent");
    let text = record_scene_journal(work.path());
    let (_dir, inputs) = open_closed_scene("absent", &text);
    let placed = inputs.placed_inputs().expect("входы размещаются");

    // Метка через 5 мкс после кадра 9, последнего в сцене: кадра нет, и соседа после метки тоже нет — метка вне
    // сцены. Последний кадр подставлять нельзя. (Метка между двумя кадрами сцены — исход `BetweenFrames`, см.
    // модульные тесты размещения.)
    let absent = probe(&placed, EV_ANCHOR_TO_ABSENT_FRAME);
    match absent.placement {
        InputPlacement::FrameNotInScene { key, key_source } => {
            assert_eq!(key.sensor_ns, frame_time(9) + 5_000);
            assert_eq!(key_source, FrameKeySource::OwnersAnchor);
        }
        other => panic!("ждали «кадра нет в сцене», получили {other:?}"),
    }

    // Приход кадра предыстории (в сцене его нет) и запись без ключа сразу после него: место названо ключом прихода.
    let thermal = placed
        .iter()
        .find(|input| input.line.input.kind() == InputKind::ThermalChanged)
        .expect("thermal_changed есть");
    match thermal.placement {
        InputPlacement::FrameNotInScene { key, key_source } => {
            assert_eq!(key.sensor_ns, frame_time(-1));
            assert_eq!(key.seq, Some(sequence_of(-1)));
            assert!(matches!(key_source, FrameKeySource::PrecedingCameraFrame { .. }));
        }
        other => panic!("ждали «кадра нет в сцене», получили {other:?}"),
    }
}

#[test]
fn a_wrong_or_missing_frame_number_is_reported_not_hidden() {
    let work = TestDir::new("journal-source-seq");
    let text = record_scene_journal(work.path());
    let (_dir, inputs) = open_closed_scene("seq", &text);
    let placed = inputs.placed_inputs().expect("входы размещаются");

    let wrong = on_main_frame(&probe(&placed, EV_ANCHOR_WITH_WRONG_SEQUENCE).placement);
    assert_eq!((wrong.0, wrong.1), (5, sequence_of(5)), "кадр найден по метке");
    assert_eq!(wrong.4, SequenceCheck::Differs { named: WRONG_SEQUENCE });
    let unnamed = on_main_frame(&probe(&placed, EV_ANCHOR_WITHOUT_SEQUENCE).placement);
    assert_eq!((unnamed.0, unnamed.4), (5, SequenceCheck::NotNamed));
}

/// Журнал с испорченными записями РЕШЕНИЙ и мусорными строками: неизвестные слова, лишние поля, не-JSON строка.
/// Входные строки не тронуты.
fn corrupt_decisions(journal_text: &str) -> String {
    let mut corrupted = Vec::new();
    let mut inserted_garbage = false;
    for line in journal_text.lines() {
        corrupted.push(if line.contains(r#""k":"video_step""#) {
            line.replace(
                r#""outcome":"submitted""#,
                r#""outcome":"слово-из-будущего","junk":{"a":[1,{"b":null}]}"#,
            )
        } else {
            line.to_owned()
        });
        // Не-JSON строка и строка неизвестного вида сразу после заголовка: ни той, ни другой номера `n` нет.
        if !inserted_garbage && line.contains(r#""k":"header""#) {
            corrupted.push("{{{ это не JSON".to_owned());
            corrupted.push(r#"{"k":"вид_из_будущего","t":1,"поле":[1,2,3]}"#.to_owned());
            inserted_garbage = true;
        }
    }
    corrupted.join("\n") + "\n"
}

#[test]
fn damaged_decision_records_give_the_same_inputs_and_places_as_a_clean_journal() {
    // Один журнал записан один раз: метки `t` и номера `n` у обеих сцен общие. Порча вносится ДО закрытия сцены, поэтому
    // печать манифеста верна в обеих и проверяется именно читатель входов, а не читатель формата.
    let work = TestDir::new("journal-source-damage");
    let clean_text = record_scene_journal(work.path());
    let damaged_text = corrupt_decisions(&clean_text);
    assert_ne!(clean_text, damaged_text);
    assert!(damaged_text.contains("слово-из-будущего") && damaged_text.contains("{{{ это не JSON"));

    let (_clean_dir, clean) = open_closed_scene("damage-clean", &clean_text);
    let (_damaged_dir, damaged) = open_closed_scene("damage-damaged", &damaged_text);

    let (clean_inputs, damaged_inputs) = (available(&clean), available(&damaged));
    assert_eq!(clean_inputs.file_check, SealCheck::Verified);
    assert_eq!(
        damaged_inputs.file_check,
        SealCheck::Verified,
        "печать верна: порча внесена до закрытия сцены"
    );
    assert_eq!(damaged_inputs.lines, clean_inputs.lines, "входы те же, строка в строку");
    assert_eq!(damaged_inputs.ordinal_gaps, clean_inputs.ordinal_gaps);
    assert_eq!(clean_inputs.unreadable_lines, 0);
    assert_eq!(
        damaged_inputs.unreadable_lines, 1,
        "не-JSON строку читатель называет, но не падает"
    );
    assert_eq!(
        damaged.placed_inputs().expect("размещение"),
        clean.placed_inputs().expect("размещение"),
        "места входов среди кадров те же"
    );
}

#[test]
fn the_warm_up_boundary_of_the_scene_splits_frames_into_warm_up_and_useful_part() {
    let work = TestDir::new("journal-source-warm-up");
    let text = record_scene_journal(work.path());
    let (_dir, inputs) = open_closed_scene("warm-up", &text);

    match inputs.brief().warm_up {
        WarmUpBoundary::EndsAt { first_useful_frame, .. } => {
            assert_eq!(first_useful_frame.sensor_timestamp.as_nanos(), frame_time(4))
        }
        other => panic!("ждали конец разгона, получили {other:?}"),
    }
    let placed = inputs.placed_inputs().expect("размещение");
    let phases: Vec<_> = placed
        .iter()
        .filter_map(|input| match (&input.line.input, &input.placement) {
            (JournalInput::CameraFrame(frame), InputPlacement::OnFrame { frame: location, .. }) => {
                Some((frame.seq, location.phase))
            }
            _ => None,
        })
        .collect();
    assert_eq!(phases.len(), 10, "кадр предыстории в сцене не стоит");
    for (seq, phase) in phases {
        let expected = if seq < sequence_of(4) {
            FramePhase::WarmUp
        } else {
            FramePhase::Useful
        };
        assert_eq!(phase, expected, "кадр с номером {seq}");
    }
}

#[test]
fn inputs_are_ordered_by_n_even_when_the_file_order_is_scrambled() {
    let work = TestDir::new("journal-source-scrambled");
    let clean_text = record_scene_journal(work.path());
    // Строки между заголовком и итогом идут в обратном порядке: файл — слияние полос по времени, и порядок входов
    // читатель обязан восстанавливать по `n`, а не по положению строки.
    let all_lines: Vec<&str> = clean_text.lines().collect();
    let (header, rest) = all_lines.split_first().expect("заголовок");
    let (footer, body) = rest.split_last().expect("итог");
    let scrambled: Vec<&str> = std::iter::once(*header)
        .chain(body.iter().rev().copied())
        .chain(std::iter::once(*footer))
        .collect();
    let scrambled_text = scrambled.join("\n") + "\n";
    assert_ne!(clean_text, scrambled_text);

    let (_clean_dir, clean) = open_closed_scene("scrambled-clean", &clean_text);
    let (_scrambled_dir, scrambled) = open_closed_scene("scrambled-scrambled", &scrambled_text);
    assert_eq!(available(&scrambled).lines, available(&clean).lines);
    assert_eq!(
        scrambled.placed_inputs().expect("размещение"),
        clean.placed_inputs().expect("размещение")
    );
}
