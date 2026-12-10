//! Тесты доски фактов горизонта: что публикуется, когда читатель просыпается, и что считается «фактов нет».

use super::*;
use crate::viewfinder::HorizonLeveling;

fn facts(counter_rotation_rad: f64) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad,
        file_tilt_rad: Some(0.0),
        leveling: HorizonLeveling::Level,
        missing_reference: false,
    }
}

fn report(counter_rotation_rad: f64) -> HorizonReport {
    HorizonReport {
        horizon: facts(counter_rotation_rad),
        display_roll: Some(AppliedDisplayRoll {
            screen_clockwise_rad: counter_rotation_rad as f32,
            zoom: 1.2,
        }),
    }
}

fn probe(
    phase: VideoPathPhase,
    horizon: Option<VideoHorizonFacts>,
    display_roll: Option<AppliedDisplayRoll>,
) -> VideoProbeSinkDiagnostics {
    VideoProbeSinkDiagnostics {
        phase,
        horizon,
        display_roll,
        ..VideoProbeSinkDiagnostics::default()
    }
}

#[test]
fn a_fresh_board_has_nothing_to_read_until_something_is_published() {
    let board = HorizonFactsBoard::new();
    assert_eq!(
        board.read_if_newer(BoardSequence::default()),
        None,
        "пустая доска: номер нулевой, читать нечего"
    );
}

#[test]
fn a_published_report_is_read_once_with_its_sequence_and_then_the_reader_is_quiet() {
    let board = HorizonFactsBoard::new();
    board.publish(Some(report(0.2)));

    let first = board
        .read_if_newer(BoardSequence::default())
        .expect("значение новее нулевого номера");
    assert_eq!(first.report, Some(report(0.2)));
    assert_eq!(
        board.read_if_newer(first.sequence),
        None,
        "с прошлого чтения ничего не менялось: читатель не получает значение повторно"
    );
}

#[test]
fn an_identical_publication_does_not_advance_the_sequence_but_a_change_does() {
    let board = HorizonFactsBoard::new();
    board.publish(Some(report(0.2)));
    let after_first = board.sequence();
    board.publish(Some(report(0.2)));
    assert_eq!(board.sequence(), after_first, "кадр без новых фактов читателя не будит");

    board.publish(Some(report(0.3)));
    assert_ne!(board.sequence(), after_first);
    let read = board.read_if_newer(after_first).expect("значение сменилось");
    assert_eq!(
        read.report,
        Some(report(0.3)),
        "читатель получает последнее значение, а не промежуточное"
    );
}

#[test]
fn losing_the_facts_is_a_published_value_not_a_stale_leftover() {
    let board = HorizonFactsBoard::new();
    board.publish(Some(report(0.2)));
    let seen = board.sequence();
    board.publish(None);
    let read = board.read_if_newer(seen).expect("потеря фактов — тоже смена значения");
    assert_eq!(read.report, None);
}

#[test]
fn clones_share_one_state_between_the_render_writer_and_the_screen_reader() {
    let writer = HorizonFactsBoard::new();
    let reader = writer.clone();
    writer.publish(Some(report(0.1)));
    assert_eq!(
        reader
            .read_if_newer(BoardSequence::default())
            .expect("значение видно клону")
            .report,
        Some(report(0.1))
    );
}

#[test]
fn a_report_exists_only_for_an_armed_path_with_stabilizer_facts() {
    let roll = AppliedDisplayRoll {
        screen_clockwise_rad: 0.2,
        zoom: 1.1,
    };
    // Путь взведён, факты и поворот есть: отчёт несёт оба.
    let armed = probe(VideoPathPhase::Armed, Some(facts(0.2)), Some(roll));
    assert_eq!(
        HorizonReport::from_probe(Some(&armed)),
        Some(HorizonReport {
            horizon: facts(0.2),
            display_roll: Some(roll),
        })
    );
    // Dual-Cam / удержанный кадр сняли поворот: факты остаются, поворота нет.
    let without_roll = probe(VideoPathPhase::Armed, Some(facts(0.2)), None);
    assert_eq!(
        HorizonReport::from_probe(Some(&without_roll)),
        Some(HorizonReport {
            horizon: facts(0.2),
            display_roll: None,
        })
    );
    // Путь снят: даже устаревшие факты в диагностике не публикуются.
    let disarmed = probe(VideoPathPhase::Disarmed, Some(facts(0.2)), Some(roll));
    assert_eq!(HorizonReport::from_probe(Some(&disarmed)), None);
    // Стабилизатор фактов не дал.
    let no_facts = probe(VideoPathPhase::Armed, None, None);
    assert_eq!(HorizonReport::from_probe(Some(&no_facts)), None);
    // Видоискателя (сессии показа) нет вовсе.
    assert_eq!(HorizonReport::from_probe(None), None);
}
