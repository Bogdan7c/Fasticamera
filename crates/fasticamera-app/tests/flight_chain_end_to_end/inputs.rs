//! Входы человека в журнале на настоящем конвейере (sim-05, пункт 7 задания P7): НАСТОЯЩИЙ движок + рендер + поток кадров
//! + журнал, а читает файл НАСТОЯЩИЙ читатель входов (`frame_journal::input_reader`), как будет читать порт.
//!
//! Что доказывается (наблюдаемый итог в файле журнала):
//! * действия человека — тап, жест зума (намерение объектива), поправка экспозиции — записаны входами с причиной
//!   `command` и КЛЮЧОМ ПРАВИЛЬНОГО КАДРА: кадр из `after` есть в этом же журнале приходом кадра (`camera_frame`) раньше
//!   самого действия по номеру `n`, и он один из последних кадров, обработанных на момент команды;
//! * при выключенных слоях журнала входы те же, что при включённых (FR108): слои добавляют только решения алгоритмов,
//!   а читатель входов их пропускает и называет в `skipped_by_kind`;
//! * в начале файла нет лишнего: у действий, сделанных ПОСЛЕ старта файла, причина `command`.

use std::collections::BTreeMap;

use camera_contract::control::ExposureBias;
use camera_contract::ids::LensFacing;
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomGesture, ZoomRatio};
use frame_journal::JournalLayer;
use frame_journal::input_reader::{InputLine, JournalInput, JournalInputs, read_journal_inputs};
use frame_journal::record::{FrameAnchor, InputCause, InputKind};

use super::stand::{ChainSetup, PipelineDelay};
use super::{TAP_X, TAP_Y, warmed_up};

/// Насколько кадров назад от действия может стоять кадр из `after`: движок обрабатывает кадры чуть позади потока кадров.
const MAX_FRAMES_BEHIND: usize = 4;

/// Что человек сделал в прогоне, в порядке действий.
struct PlayedRun {
    lines: Vec<InputLine>,
    skipped_by_kind: BTreeMap<String, u64>,
}

/// Играет: тап, зум, поправка экспозиции. `layers` — какие слои журнала включены.
fn play(label: &'static str, layers: &'static [JournalLayer]) -> Option<PlayedRun> {
    let mut setup = ChainSetup::new(label, PipelineDelay::frames(4));
    setup.layers = layers;
    let mut stand = warmed_up(setup)?;
    stand.tap(TAP_X, TAP_Y);
    stand.wait_point_held();
    stand.run(12);
    stand.publish_lens_intent(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::ONE,
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::NotNeeded,
    });
    stand.run(12);
    stand
        .handle()
        .set_exposure_bias(ExposureBias::from_ev(1.0).expect("1 EV"))
        .expect("команда принята");
    stand.run(12);
    let run = stand.finish();
    let JournalInputs::Available {
        lines,
        skipped_by_kind,
        ordinal_gaps,
        unreadable_lines,
        ..
    } = read_journal_inputs(run.path()).expect("журнал читается читателем входов")
    else {
        panic!("журнал схемы старше входов");
    };
    assert!(ordinal_gaps.is_empty(), "дыр в номерах нет: {ordinal_gaps:?}");
    assert_eq!(unreadable_lines, 0);
    Some(PlayedRun { lines, skipped_by_kind })
}

fn command_inputs_of(lines: &[InputLine], kind: InputKind) -> Vec<&InputLine> {
    lines
        .iter()
        .filter(|line| line.input.kind() == kind && frame_journal_cause(&line.input) == InputCause::Command)
        .collect()
}

/// Причина записи входа (читатель держит её в контексте действия).
fn frame_journal_cause(input: &JournalInput) -> InputCause {
    scene_inputs::cause_of(input)
}

/// Кадр, названный в `after` действия, или `None`, если владелец ключа не назвал.
fn anchor_of(input: &JournalInput) -> Option<FrameAnchor> {
    match input {
        JournalInput::MeteringPoint(action) => action.context.after,
        JournalInput::LensIntent(action) => action.context.after,
        JournalInput::ExposureBias(action) => action.context.after,
        other => panic!("у входа {:?} здесь ключ кадра не проверяется", other.kind()),
    }
}

/// Проверяет, что кадр из `after` — недавний приход кадра ЭТОГО журнала, стоящий раньше действия по номеру `n`.
fn assert_anchor_is_a_recent_frame_before(action: &InputLine, lines: &[InputLine]) {
    let anchor = anchor_of(&action.input)
        .unwrap_or_else(|| panic!("вход n={} ({:?}) без ключа кадра", action.n, action.input.kind()));
    let frames_before: Vec<&_> = lines
        .iter()
        .filter(|line| line.n < action.n)
        .filter_map(|line| match &line.input {
            JournalInput::CameraFrame(frame) => Some(frame),
            _ => None,
        })
        .collect();
    let position_from_end = frames_before
        .iter()
        .rev()
        .position(|frame| frame.sensor_ns == anchor.sensor_ns)
        .unwrap_or_else(|| {
            panic!(
                "кадра с меткой {} (after действия n={}) нет среди приходов кадров до действия",
                anchor.sensor_ns, action.n
            )
        });
    assert!(
        position_from_end <= MAX_FRAMES_BEHIND,
        "after действия n={} стоит на {position_from_end} кадров позади последнего пришедшего (допуск {MAX_FRAMES_BEHIND})",
        action.n
    );
    let frame = frames_before[frames_before.len() - 1 - position_from_end];
    // Движок называет кадр меткой сенсора и номером кадра камеры; номера потока кадров (`seq`) у него может не быть.
    // Что названо, то обязано совпасть с приходом кадра.
    if let Some(seq) = anchor.seq {
        assert_eq!(seq, frame.seq, "номер кадра потока в ключе совпадает с приходом кадра");
    }
    assert!(
        anchor.seq.is_some() || anchor.frame_number.is_some(),
        "кроме метки сенсора ключ называет номер кадра"
    );
    if let Some(number) = anchor.frame_number {
        assert_eq!(
            Some(number),
            frame.frame_number,
            "номер кадра камеры в ключе совпадает с приходом кадра"
        );
    }
}

#[test]
fn human_actions_carry_the_key_of_the_frame_the_engine_had_processed_when_the_command_arrived() {
    let Some(played) = play("inputs-keys", &[]) else {
        return;
    };

    let taps = command_inputs_of(&played.lines, InputKind::MeteringPoint);
    let lens = command_inputs_of(&played.lines, InputKind::LensIntent);
    let bias = command_inputs_of(&played.lines, InputKind::ExposureBias);

    assert_eq!(taps.len(), 1, "один тап — одна запись");
    assert_eq!(lens.len(), 1, "один жест зума — одна запись");
    assert_eq!(bias.len(), 1, "одна поправка — одна запись");
    for action in taps.iter().chain(&lens).chain(&bias) {
        assert_anchor_is_a_recent_frame_before(action, &played.lines);
    }
    // Порядок действий человека сохранён номером `n`: тап, зум, поправка.
    assert!(
        taps[0].n < lens[0].n && lens[0].n < bias[0].n,
        "порядок n: {} {} {}",
        taps[0].n,
        lens[0].n,
        bias[0].n
    );
}

/// Что человек сделал, без слоёв: (вид, причина, есть ли ключ кадра) по порядку номеров.
fn human_signature(lines: &[InputLine]) -> Vec<(&'static str, InputCause, bool)> {
    lines
        .iter()
        .filter(|line| scene_inputs::is_human_action(line.input.kind()))
        .map(|line| {
            let has_anchor = match &line.input {
                JournalInput::MeteringPoint(_) | JournalInput::LensIntent(_) | JournalInput::ExposureBias(_) => {
                    anchor_of(&line.input).is_some()
                }
                _ => false,
            };
            (
                scene_inputs::kind_label(line.input.kind()),
                frame_journal_cause(&line.input),
                has_anchor,
            )
        })
        .collect()
}

#[test]
fn the_layers_add_only_decisions_and_the_human_inputs_stay_the_same() {
    let (Some(without_layers), Some(with_layers)) = (
        play("inputs-layers-off", &[]),
        play(
            "inputs-layers-on",
            &[JournalLayer::Exposure, JournalLayer::White, JournalLayer::Focus],
        ),
    ) else {
        return;
    };

    let decisions_off: u64 = without_layers
        .skipped_by_kind
        .iter()
        .filter(|(kind, _)| kind.starts_with("ae_frame") || kind.starts_with("white_frame"))
        .map(|(_, count)| *count)
        .sum();
    let decisions_on: u64 = with_layers
        .skipped_by_kind
        .iter()
        .filter(|(kind, _)| kind.starts_with("ae_frame") || kind.starts_with("white_frame"))
        .map(|(_, count)| *count)
        .sum();

    assert_eq!(
        decisions_off, 0,
        "слои выключены: решений алгоритма в журнале нет ({:?})",
        without_layers.skipped_by_kind
    );
    assert!(
        decisions_on > 0,
        "слои включены: решения есть ({:?})",
        with_layers.skipped_by_kind
    );
    assert_eq!(
        human_signature(&without_layers.lines),
        human_signature(&with_layers.lines),
        "входы человека не зависят от слоёв (FR108)"
    );
    assert!(
        !human_signature(&without_layers.lines).is_empty(),
        "без слоёв входы человека на месте"
    );
}
