//! Презентер плашки: что показывает по статусу рекордера, не повторяет одинаковый текст, уступает чужой подсказке и
//! возвращается после её очистки, держит причину отказа ограниченное время.

use std::sync::Arc;
use std::time::{Duration, Instant};

use raw_series::SeriesOutcome;
use raw_series_recorder::{BeginOutcome, FreeSpaceError, UnavailableReason};
use shell_contract::operator_prompt::{OperatorPromptKind, OperatorPromptService};

use super::*;
use crate::operator_prompt_fake::FakePrompts;
use crate::series_recording::prompts::PlateAwarePrompts;
use crate::series_recording::test_support::{FakeRecorder, last_series};

struct FixedFreeSpace(Option<u64>);

impl FreeSpacePort for FixedFreeSpace {
    fn free_bytes(&self, _directory: &std::path::Path) -> Result<u64, FreeSpaceError> {
        self.0.ok_or_else(|| FreeSpaceError {
            message: "нет".to_owned(),
        })
    }
}

struct Rig {
    core: PresenterCore,
    recorder: Arc<FakeRecorder>,
    platform: Arc<FakePrompts>,
    scenario_side: PlateAwarePrompts,
    refusals: Arc<RefusalNotes>,
}

fn rig() -> Rig {
    let recorder = FakeRecorder::new();
    let platform = Arc::new(FakePrompts::default());
    let ownership = Arc::new(PlateOwnership::default());
    let refusals = Arc::new(RefusalNotes::default());
    let core = PresenterCore {
        idle_since: std::sync::Mutex::new(None),
        parts: PresenterParts {
            recorder: Arc::clone(&recorder) as _,
            free_space: Arc::new(FixedFreeSpace(Some(41_200_000_000))),
            series_root: "/series".into(),
            prompts: Arc::clone(&platform) as _,
            ownership: Arc::clone(&ownership),
            refusals: Arc::clone(&refusals),
            config: PlateConfig::default(),
        },
    };
    let scenario_side = PlateAwarePrompts::new(Arc::clone(&platform) as Arc<dyn OperatorPromptService>, ownership);
    Rig {
        core,
        recorder,
        platform,
        scenario_side,
        refusals,
    }
}

#[test]
fn ready_plate_is_shown_once_and_not_repeated_while_the_text_is_the_same() {
    let rig = rig();
    let now = Instant::now();
    assert_eq!(rig.core.present_once(now), Presentation::Shown);
    assert_eq!(rig.core.present_once(now), Presentation::Unchanged);
    assert_eq!(rig.core.present_once(now), Presentation::Unchanged);
    let shown = rig.platform.shown();
    assert_eq!(shown.len(), 1, "платформе ушла одна команда, а не три");
    assert_eq!(shown[0].headline(), "REC готов · свободно 41,2 ГБ");
}

#[test]
fn after_a_series_the_plate_reports_the_last_series_and_changes_text() {
    let rig = rig();
    let now = Instant::now();
    rig.core.present_once(now);
    rig.recorder.pretend_recording();
    assert_eq!(rig.core.present_once(now), Presentation::Shown);
    assert_eq!(
        rig.platform.shown().last().expect("показано").headline(),
        "REC · идёт запись"
    );
    rig.recorder
        .finish_with(last_series("20261129-183012_cam2", SeriesOutcome::Completed, 180, 0));
    assert_eq!(rig.core.present_once(now), Presentation::Shown);
    let last = rig.platform.shown().pop().expect("показано");
    assert_eq!(
        last.detail(),
        "последняя 20261129-183012_cam2: 180 кадров, пропусков 0, годна"
    );
}

#[test]
fn plate_yields_to_a_scenario_prompt_and_returns_after_the_scenario_cleared_it() {
    let rig = rig();
    let now = Instant::now();
    rig.core.present_once(now);
    let scenario_prompt = OperatorPrompt::new(OperatorPromptKind::Act, "ЗАКРОЙ ОБЪЕКТИВ", "шаг 2");
    rig.scenario_side.show(&scenario_prompt);
    assert_eq!(rig.core.present_once(now), Presentation::YieldedToForeign);
    assert_eq!(
        rig.platform.shown().last(),
        Some(&scenario_prompt),
        "чужую подсказку не перебили"
    );
    // Конец сценария: маршрутизатор очищает плашку — тот же текст плашки записи показывается снова.
    rig.scenario_side.clear();
    assert_eq!(rig.core.present_once(now), Presentation::Shown);
    assert_eq!(
        rig.platform.shown().last().expect("показано").headline(),
        "REC готов · свободно 41,2 ГБ"
    );
}

#[test]
fn refusal_is_shown_for_the_hold_time_then_the_normal_status_returns() {
    let rig = rig();
    let start = Instant::now();
    rig.refusals.note(
        start,
        refusal_plate(&BeginOutcome::Unavailable(UnavailableReason::Cancelled)),
    );
    assert_eq!(
        rig.core.present_once(start + Duration::from_millis(100)),
        Presentation::Shown
    );
    assert_eq!(
        rig.platform.shown().last().expect("показано").headline(),
        "REC · серия не началась"
    );
    // Срок вышел (4 с по умолчанию): плашка возвращается к статусу.
    assert_eq!(
        rig.core.present_once(start + Duration::from_secs(5)),
        Presentation::Shown
    );
    assert_eq!(
        rig.platform.shown().last().expect("показано").headline(),
        "REC готов · свободно 41,2 ГБ"
    );
}

#[test]
fn running_series_wins_over_an_old_refusal() {
    let rig = rig();
    let now = Instant::now();
    rig.refusals.note(now, refusal_plate(&BeginOutcome::Busy));
    rig.recorder.pretend_recording();
    rig.core.present_once(now);
    assert_eq!(
        rig.platform.shown().last().expect("показано").headline(),
        "REC · идёт запись"
    );
}

#[test]
fn unknown_free_space_is_named_in_words() {
    let mut rig = rig();
    rig.core.parts.free_space = Arc::new(FixedFreeSpace(None));
    rig.core.present_once(Instant::now());
    assert!(rig.platform.shown()[0].headline().contains("неизвестно"));
}

#[test]
fn idle_plate_is_withdrawn_after_the_idle_display_time_and_comes_back_with_the_next_series() {
    let rig = rig();
    let start = Instant::now();
    assert_eq!(
        rig.core.present_once(start),
        Presentation::Shown,
        "после запуска «REC готов» виден"
    );
    // Простой дольше idle_display_ms (5 с): плашка убрана одной командой и больше не шлётся.
    let later = start + Duration::from_secs(6);
    assert_eq!(rig.core.present_once(later), Presentation::Withdrawn);
    assert_eq!(rig.platform.clear_count(), 1, "платформе ушла одна очистка");
    assert_eq!(rig.core.present_once(later), Presentation::AlreadyHidden);
    assert_eq!(rig.platform.clear_count(), 1, "повторной очистки нет");
    // Новая серия возвращает плашку, её итог виден ещё 5 с от конца серии, потом снова убран.
    rig.recorder.pretend_recording();
    assert_eq!(rig.core.present_once(later), Presentation::Shown);
    rig.recorder
        .finish_with(last_series("20261129-183012_cam2", SeriesOutcome::Completed, 180, 0));
    let finished = later + Duration::from_secs(3);
    assert_eq!(rig.core.present_once(finished), Presentation::Shown);
    assert!(
        rig.platform
            .shown()
            .last()
            .expect("итог")
            .detail()
            .contains("180 кадров")
    );
    assert_eq!(
        rig.core.present_once(finished + Duration::from_secs(4)),
        Presentation::Unchanged,
        "итог ещё в своём сроке"
    );
    assert_eq!(
        rig.core.present_once(finished + Duration::from_secs(6)),
        Presentation::Withdrawn
    );
}

#[test]
fn withdrawing_never_clears_a_scenario_prompt() {
    let rig = rig();
    let start = Instant::now();
    rig.core.present_once(start);
    let scenario_prompt = OperatorPrompt::new(OperatorPromptKind::Act, "ЗАКРОЙ ОБЪЕКТИВ", "шаг 2");
    rig.scenario_side.show(&scenario_prompt);
    let clears_before = rig.platform.clear_count();
    assert_eq!(
        rig.core.present_once(start + Duration::from_secs(6)),
        Presentation::YieldedToForeign
    );
    assert_eq!(
        rig.platform.clear_count(),
        clears_before,
        "чужую подсказку плашка записи не снимает"
    );
}
