//! Расписание темпа телефона: метки записи переводятся на часы прогона, отступления называются.

use camera_source::NoticeBoard;
use scene_inputs::PhoneAnswer;
use shell_contract::white_schedule::{WhiteExchangeSchedule, WhiteExchangeTurn, WhiteTempoReport};

use super::*;
use crate::journal::RunJournal;
use crate::scene_time::SceneTime;

/// Кадры сцены идут через 10 нс, отрезок начат в 1000 (часы телефона) ↔ 50000 (часы прогона).
const FRAMES: [i64; 6] = [1_000, 1_010, 1_020, 1_030, 1_040, 1_050];
const FIRST_PC: i64 = 50_000;

fn pc(scene_ns: i64) -> i64 {
    FIRST_PC + (scene_ns - FRAMES[0])
}

struct Rig {
    schedule: PhoneSchedule,
    notices: NoticeBoard,
    directory: std::path::PathBuf,
}

impl Rig {
    /// `answers`: (метка источника, метка кадра учёта) в порядке записей телефона. Отрезок — с первого кадра сцены.
    fn new(label: &str, answers: &[(i64, i64)], last_ns: i64) -> Self {
        Self::over(label, answers, FRAMES[0]..=last_ns)
    }

    fn over(label: &str, answers: &[(i64, i64)], segment: std::ops::RangeInclusive<i64>) -> Self {
        let recorded = PhoneTempoInputs {
            answers: answers
                .iter()
                .zip(0..)
                .map(|(&(source, taken_on_ns), order)| (source, PhoneAnswer { taken_on_ns, order }))
                .collect(),
            ..PhoneTempoInputs::default()
        };
        Self::recorded(label, recorded, segment)
    }

    fn recorded(label: &str, recorded: PhoneTempoInputs, segment: std::ops::RangeInclusive<i64>) -> Self {
        let directory = std::env::temp_dir().join(format!("phone-tempo-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("каталог");
        let time = SceneTime::running(FIRST_PC, std::time::Duration::ZERO, std::time::Duration::from_millis(1));
        let journal = RunJournal::create(&directory.join("run.jsonl"), 16, time).expect("журнал");
        let notices = NoticeBoard::default();
        let timeline = PlaybackTimeline::default();
        let name = crate::timeline::SceneName(std::sync::Arc::from("проба"));
        timeline.begin_leg(name, FRAMES[0], FIRST_PC);
        let schedule = PhoneSchedule::new(ScheduleSetup {
            recorded,
            frames_ns: FRAMES.to_vec(),
            first_ns: *segment.start(),
            last_ns: *segment.end(),
            timeline,
            notices: Notices {
                board: notices.clone(),
                journal,
            },
            unsupported: Vec::new(),
        });
        Self {
            schedule,
            notices,
            directory,
        }
    }

    fn deviation_raised(&self) -> bool {
        self.raised("tempo.deviation")
    }

    fn raised(&self, key: &str) -> bool {
        self.notices.snapshot().iter().any(|notice| notice.key.as_str() == key)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.directory).ok();
    }
}

#[test]
fn a_turn_is_the_recorded_delay_on_the_run_clock() {
    let rig = Rig::new("turn", &[(1_010, 1_040), (1_000, 1_040)], 1_050);

    assert_eq!(
        rig.schedule.turn_of(pc(1_010)),
        Some(AnswerTurn {
            taken_on_sensor_ns: pc(1_040),
            order: 0
        })
    );
    assert_eq!(rig.schedule.turn_of(pc(1_000)).map(|turn| turn.order), Some(1));
    assert_eq!(rig.schedule.turn_of(pc(1_020)), None, "телефон этот ответ не учёл");
    assert_eq!(rig.schedule.turn_of(FIRST_PC - 1), None, "кадр подготовки");
}

#[test]
fn a_turn_beyond_the_segment_is_never_awaited() {
    let rig = Rig::new("segment", &[(1_010, 1_040)], 1_030);
    assert_eq!(rig.schedule.turn_of(pc(1_010)), None);
    rig.schedule.note_taken(pc(1_010), pc(1_020));
    let report = rig.schedule.report();
    assert_eq!(
        (report.answers_unscheduled, report.answers_early),
        (1, 0),
        "обрезанный отрезок — не отступление"
    );
}

#[test]
fn taken_answers_are_judged_against_the_recording() {
    let rig = Rig::new("judge", &[(1_000, 1_020), (1_010, 1_030), (1_020, 1_030)], 1_050);

    rig.schedule.note_taken(pc(1_000), pc(1_020));
    assert!(!rig.deviation_raised(), "точно в срок — не отступление");
    rig.schedule.note_taken(pc(1_010), pc(1_020));
    rig.schedule.note_taken(pc(1_020), pc(1_040));
    rig.schedule.note_taken(pc(1_030), pc(1_040));

    let report = rig.schedule.report();
    assert_eq!(
        (
            report.answers_on_schedule,
            report.answers_early,
            report.answers_late,
            report.answers_unscheduled
        ),
        (1, 1, 1, 1)
    );
    // Опоздания в кадрах сцены: 0→2, 1→2, 2→4, 3→4.
    assert_eq!(report.delays, [(1, 2), (2, 2)].into_iter().collect());
    assert!(rig.deviation_raised());
}

#[test]
fn a_released_schedule_is_silent_and_counts_nothing_more() {
    let rig = Rig::new("release", &[(1_000, 1_040)], 1_050);
    rig.schedule.release();
    assert_eq!(rig.schedule.turn_of(pc(1_000)), None);
    rig.schedule.note_taken(pc(1_000), pc(1_010));
    assert_eq!(
        rig.schedule.report(),
        PhoneTempoReport {
            answers_never_taken: 1,
            ..PhoneTempoReport::default()
        }
    );
}

/// Сумма счётчиков, в которые расходятся записанные ответы отрезка.
fn accounted_for(report: &PhoneTempoReport) -> u64 {
    report.answers_on_schedule
        + report.answers_early
        + report.answers_late
        + report.answers_never_taken
        + report.answers_skipped
}

/// Пять записанных ответов: каждый учтён телефоном через два кадра, последний — через кадр.
const RECORDED: [(i64, i64); 5] = [
    (1_000, 1_020),
    (1_010, 1_030),
    (1_020, 1_040),
    (1_030, 1_050),
    (1_040, 1_050),
];

#[test]
fn answers_the_run_never_reached_are_a_tail_and_not_a_deviation() {
    let rig = Rig::new("tail", &RECORDED, 1_050);
    rig.schedule.note_taken(pc(1_000), pc(1_020));
    rig.schedule.note_taken(pc(1_010), pc(1_030));
    rig.schedule.release();
    rig.schedule.release();

    let report = rig.schedule.report();
    assert_eq!(
        (report.answers_never_taken, report.answers_skipped),
        (3, 0),
        "кадры учёта 1040 и 1050 прогон не готовил"
    );
    assert_eq!(accounted_for(&report), 5, "{report:?}");
    assert!(!rig.deviation_raised());
}

#[test]
fn an_answer_the_run_went_past_without_is_a_deviation() {
    let rig = Rig::new("skipped", &RECORDED, 1_050);
    rig.schedule.note_taken(pc(1_000), pc(1_020));
    rig.schedule.note_taken(pc(1_020), pc(1_040));
    assert!(!rig.deviation_raised(), "пока прогон идёт, пропуск не подведён");
    rig.schedule.release();

    let report = rig.schedule.report();
    assert_eq!(
        (
            report.answers_on_schedule,
            report.answers_skipped,
            report.answers_never_taken
        ),
        (2, 1, 2),
        "ответ кадра 1010 ждали на 1030, а прогон дошёл до 1040"
    );
    assert_eq!(accounted_for(&report), 5, "{report:?}");
    assert!(rig.deviation_raised());
}

#[test]
fn answers_of_frames_outside_the_segment_are_not_expected() {
    let rig = Rig::over("cut", &RECORDED, 1_010..=1_040);
    rig.schedule.release();

    // На отрезке 1010..=1040 повторить можно только ответы кадров 1010 и 1020.
    let report = rig.schedule.report();
    assert_eq!(report.answers_never_taken, 2, "{report:?}");
    assert_eq!(accounted_for(&report), 2, "{report:?}");
}

/// Обмены о белой: (кадр ответа, кадр указания) у телефона.
fn white_rig(label: &str, exchanges: &[(i64, i64)]) -> Rig {
    let recorded = PhoneTempoInputs {
        white: exchanges.iter().copied().collect(),
        ..PhoneTempoInputs::default()
    };
    Rig::recorded(label, recorded, FRAMES[0]..=FRAMES[5])
}

#[test]
fn an_exchange_is_offered_on_its_frame_on_the_run_clock() {
    let rig = white_rig("white-turn", &[(1_010, 1_030)]);

    assert_eq!(rig.schedule.exchange_answered_on(pc(1_000)), None);
    assert_eq!(
        rig.schedule.exchange_answered_on(pc(1_010)),
        Some(WhiteExchangeTurn {
            answered_on_sensor_ns: pc(1_010),
            seen_on_sensor_ns: pc(1_030),
        })
    );
    assert_eq!(rig.schedule.exchange_answered_on(FIRST_PC - 1), None, "кадр подготовки");
}

#[test]
fn every_recorded_exchange_lands_in_one_white_counter() {
    let rig = white_rig(
        "white-judge",
        &[(1_000, 1_010), (1_010, 1_020), (1_020, 1_030), (1_040, 1_050)],
    );
    for frame in [1_000, 1_010, 1_020, 1_030] {
        let _ = rig.schedule.exchange_answered_on(pc(frame));
    }
    // Первый — в срок, второй — указание на чужом кадре, на третьем прогон не ответил, до четвёртого не дошёл.
    rig.schedule.note_answered(pc(1_000));
    rig.schedule.note_seen(pc(1_000), pc(1_010));
    rig.schedule.note_answered(pc(1_010));
    rig.schedule.note_seen(pc(1_010), pc(1_030));
    rig.schedule.note_request_never_shown();
    rig.schedule.release();

    assert_eq!(
        rig.schedule.report().white,
        WhiteTempoReport {
            exchanges_on_schedule: 1,
            answers_missing: 1,
            directives_off_schedule: 1,
            exchanges_never_reached: 1,
            requests_never_shown: 1,
        }
    );
    assert!(rig.raised("tempo.white"));
}

#[test]
fn an_exchange_the_run_stopped_short_of_is_not_a_deviation() {
    let rig = white_rig("white-tail", &[(1_000, 1_010), (1_020, 1_040)]);
    let _ = rig.schedule.exchange_answered_on(pc(1_000));
    rig.schedule.note_answered(pc(1_000));
    let _ = rig.schedule.exchange_answered_on(pc(1_010));
    rig.schedule.note_seen(pc(1_000), pc(1_010));
    let _ = rig.schedule.exchange_answered_on(pc(1_020));
    rig.schedule.note_answered(pc(1_020));
    rig.schedule.release();

    let white = rig.schedule.report().white;
    assert_eq!(
        (white.exchanges_on_schedule, white.exchanges_never_reached),
        (1, 1),
        "{white:?}"
    );
    assert!(!rig.raised("tempo.white"), "обрыв отрезка — не отступление");
}
