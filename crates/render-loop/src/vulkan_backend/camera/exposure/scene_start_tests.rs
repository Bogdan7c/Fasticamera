//! Начало RAW-сцены для AE без GPU (E98, E99, FR87): после сброса AE выдаёт то же, что свежий AE на тех же кадрах.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала"
)]

use super::test_support::*;
use super::*;

/// Кадров до сцены: AE успевает сойтись, перестать «двигаться» и поставить цель.
const SETTLE_FRAMES: usize = 90;
/// Кадров сцены, которые сравниваются с портом.
const SCENE_FRAMES: usize = 90;

/// Что AE решил на кадре сцены: подтяжка кадра, заявка на статистику и предложение, ушедшее движку на этом кадре.
#[derive(Debug, Clone, PartialEq)]
struct FrameDecision {
    gain: ExposureGain,
    statistics: StatisticsDemand,
    proposal: Option<ExposureProposal>,
}

/// Прогоняет `count` кадров сцены с экспозицией кадра `exposure` и статистикой `scene`; решения по кадрам.
fn run_scene(harness: &mut Harness, count: usize, exposure: Exposure, scene: &AwbStatistics) -> Vec<FrameDecision> {
    (0..count)
        .map(|_| {
            let plan = harness.step(Some(exposure), scene);
            FrameDecision {
                gain: plan.gain,
                statistics: plan.statistics,
                proposal: harness.runner.published_on_frame,
            }
        })
        .collect()
}

/// Телефон: AE прожил сцену `before` (яркую), потом началась сцена `after` (тёмная) со сбросом или без него.
fn phone_decisions(reset_at_scene_start: bool) -> Vec<FrameDecision> {
    let mut phone = Harness::new();
    phone.steps(SETTLE_FRAMES, Some(UNIT_EXPOSURE), &uniform_scene(BRIGHT_VALUE));
    if reset_at_scene_start {
        phone.runner.begin_scene();
    }
    run_scene(&mut phone, SCENE_FRAMES, UNIT_EXPOSURE, &uniform_scene(DARK_VALUE))
}

/// Порт: свежий AE, ему подают только кадры сцены, с теми же номерами кадров и метками времени.
fn port_decisions() -> Vec<FrameDecision> {
    let mut port = Harness::new();
    port.next_index = i64::try_from(SETTLE_FRAMES).unwrap();
    run_scene(&mut port, SCENE_FRAMES, UNIT_EXPOSURE, &uniform_scene(DARK_VALUE))
}

#[test]
fn after_the_reset_the_ae_decides_exactly_like_a_fresh_one_on_the_same_scene_frames() {
    let phone = phone_decisions(true);
    let port = port_decisions();
    assert_eq!(phone.len(), port.len());
    for (index, (phone_frame, port_frame)) in phone.iter().zip(&port).enumerate() {
        assert_eq!(
            phone_frame, port_frame,
            "кадр {index} сцены: телефон разошёлся с портом"
        );
    }
    // Предусловие осмысленности: порт на тёмной сцене действительно что-то предлагает и просит статистику.
    assert!(
        port.iter().any(|frame| frame.proposal.is_some()),
        "сцена даёт предложения"
    );
    assert!(
        port.iter()
            .any(|frame| matches!(frame.statistics, StatisticsDemand::EveryFrame(_))),
        "холодный старт просит статистику на каждом кадре"
    );
}

#[test]
fn without_the_reset_the_same_frames_decide_differently() {
    // Контроль: сброс что-то меняет. Без него яркая сцена до границы держит цель и холодного старта у тёмной нет.
    let without_reset = phone_decisions(false);
    let port = port_decisions();
    assert_ne!(without_reset, port, "без сброса решения AE не совпадают с портом");
}

#[test]
fn the_reset_restarts_the_cold_start_and_drops_the_target() {
    let mut harness = Harness::new();
    harness.steps(SETTLE_FRAMES, Some(UNIT_EXPOSURE), &uniform_scene(BRIGHT_VALUE));
    assert!(harness.runner.has_estimate, "до сцены замер принят");
    assert!(harness.runner.controller.target_log2().is_some(), "до сцены цель есть");

    harness.runner.begin_scene();

    assert!(!harness.runner.has_estimate, "после сброса оценки нет: холодный старт");
    assert_eq!(harness.runner.controller.target_log2(), None, "цели нет");
    assert_eq!(harness.runner.last_proposal, None);
    // Холодный старт первого кадра сцены: статистика на каждом кадре, пока оценки нет.
    let plan = harness.step(Some(UNIT_EXPOSURE), &uniform_scene(DARK_VALUE));
    assert!(matches!(plan.statistics, StatisticsDemand::EveryFrame(_)));
}

#[test]
fn statistics_of_a_frame_planned_before_the_reset_is_dropped_as_foreign() {
    let mut harness = Harness::new();
    harness.steps(10, Some(UNIT_EXPOSURE), &uniform_scene(BRIGHT_VALUE));
    // Кадр спланирован до границы, его слот соберётся после неё.
    let stream = Arc::clone(&harness.stream);
    let late = frame_at(&stream, 11, Some(UNIT_EXPOSURE));
    let late_plan = harness.runner.plan_frame(&late);
    let accepted_before = harness.runner.diagnostics().counters.accepted;
    let stale_before = harness.runner.diagnostics().counters.statistics_stale;

    harness.runner.begin_scene();
    harness.runner.ingest_statistics(
        late_plan.stream,
        identity_of(&late),
        &facts_of(&late),
        &uniform_scene(DARK_VALUE),
    );

    let counters = harness.runner.diagnostics().counters;
    assert_eq!(
        counters.statistics_stale,
        stale_before + 1,
        "статистика прежней эпохи отброшена"
    );
    assert_eq!(counters.accepted, accepted_before, "и замером не стала");
    assert!(!harness.runner.has_estimate, "оценка сцены не взята из кадра до сцены");
}

#[test]
fn the_reset_keeps_the_human_intent_of_the_metering_point() {
    // Точка замера — намерение человека (указание движка): сброс её не трогает, и сцена меряется по той же области.
    let mut harness = Harness::new();
    harness.directives.publish(point_directive(0.5, 0.5, 7));
    harness.steps(20, Some(UNIT_EXPOSURE), &uniform_scene(BRIGHT_VALUE));
    let area_before = harness.runner.diagnostics().metered_area;
    assert_ne!(area_before, MeteredArea::WholeFrame, "точка принята");

    harness.runner.begin_scene();
    harness.step(Some(UNIT_EXPOSURE), &uniform_scene(DARK_VALUE));

    assert_eq!(harness.runner.diagnostics().metered_area, area_before);
}
