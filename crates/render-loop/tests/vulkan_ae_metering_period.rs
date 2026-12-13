//! Живая смена частоты замера автоматики на настоящем драйвере (RADV, полная validation; FR39, настройка «Metering
//! Rate»): та же стенд-цепочка «сцена → статистика → замер», что у `vulkan_ae_scene`.
//!
//! Доказывается по реальной доле кадров со статистикой (`StatisticsDiagnostics.requested / skipped_by_period`), а не
//! по самой команде:
//! * команда `SetStatisticsPeriod` на РАБОТАЮЩЕМ рендере меняет долю: период 4 → ≈ 1/4 кадров, 1 → все кадры, 15 → ≈ 1/15;
//! * смена не сбрасывает цикл и принятое значение переживает пересоздание сессии показа (потеря и возврат окна);
//! * замеры автоматики (`counters.accepted`) идут с той же частотой, что статистика.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod ae_rig;
mod awb_support;
mod support;
mod vulkan_support;
mod white_engine;

use std::num::NonZeroU32;

use ae_rig::{AeRig, SURFACE_SIZE, converged_rig};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{StatisticsDiagnostics, ViewfinderCommand, ViewfinderCommandOutcome};
use support::fake_surface;

fn period(every_n_frames: u32) -> NonZeroU32 {
    NonZeroU32::new(every_n_frames).expect("период не нулевой")
}

fn schedule_of(rig: &mut AeRig) -> StatisticsDiagnostics {
    rig.viewfinder().statistics.expect("у AE есть расписание статистики")
}

/// Что прибавилось в расписании за `frames` кадров стенда: (посчитано, пропущено по периоду).
fn schedule_growth(rig: &mut AeRig, frames: usize) -> (u64, u64) {
    let before = schedule_of(rig);
    rig.run(frames);
    let after = schedule_of(rig);
    (
        after.requested - before.requested,
        after.skipped_by_period - before.skipped_by_period,
    )
}

fn set_period(rig: &mut AeRig, every_n_frames: u32) -> ViewfinderCommandOutcome {
    rig.backend
        .apply_viewfinder_command(ViewfinderCommand::SetStatisticsPeriod(period(every_n_frames)))
}

#[test]
fn a_live_period_change_changes_the_real_share_of_frames_with_statistics() {
    // `converged_rig`: холодный старт AE кончился, дальше статистика идёт строго по периоду.
    let Some((mut rig, journal)) = converged_rig() else {
        return;
    };
    assert_eq!(schedule_of(&mut rig).every_n_frames, 4, "стартовый период — из конфига");
    let (computed, skipped) = schedule_growth(&mut rig, 60);
    assert_eq!((computed, skipped), (15, 45), "период 4: 15 замеров на 60 кадров");

    assert_eq!(set_period(&mut rig, 1), ViewfinderCommandOutcome::Applied);
    assert_eq!(
        schedule_of(&mut rig).every_n_frames,
        1,
        "расписание живой сессии подхватило период"
    );
    let (computed, skipped) = schedule_growth(&mut rig, 60);
    assert_eq!((computed, skipped), (60, 0), "период 1: статистика на каждом кадре");

    assert_eq!(set_period(&mut rig, 15), ViewfinderCommandOutcome::Applied);
    let (computed, skipped) = schedule_growth(&mut rig, 60);
    assert_eq!(
        (computed, skipped),
        (4, 56),
        "период 15: 4 замера на 60 кадров (при 60 к/с — 4 замера в секунду)"
    );

    assert_eq!(
        set_period(&mut rig, 15),
        ViewfinderCommandOutcome::AlreadyInEffect,
        "повтор того же периода — тишина"
    );
    rig.finish(&journal);
}

#[test]
fn ae_measurements_follow_the_period_and_the_loop_keeps_holding_the_exposure() {
    let Some((mut rig, journal)) = converged_rig() else {
        return;
    };
    let accepted_before = rig.viewfinder().auto_exposure.expect("AE включён").counters.accepted;
    assert_eq!(set_period(&mut rig, 1), ViewfinderCommandOutcome::Applied);
    rig.run(40);
    let every_frame = rig.viewfinder().auto_exposure.expect("AE включён").counters.accepted;
    assert!(
        every_frame >= accepted_before + 38,
        "при периоде 1 замеры AE идут почти на каждом кадре: {accepted_before} -> {every_frame}"
    );
    assert_eq!(set_period(&mut rig, 15), ViewfinderCommandOutcome::Applied);
    rig.run(60);
    let sparse = rig.viewfinder().auto_exposure.expect("AE включён").counters.accepted;
    assert!(
        (3..=5).contains(&(sparse - every_frame)),
        "при периоде 15 за 60 кадров 4 замера: {every_frame} -> {sparse}"
    );
    let exposure_start = rig.history[rig.history.len() - 10].sensor_product;
    let exposure_end = rig.history[rig.history.len() - 1].sensor_product;
    assert!(
        (exposure_end / exposure_start - 1.0).abs() < 0.02,
        "экспозиция сошедшегося контура стоит и при редком замере: {exposure_start} -> {exposure_end}"
    );
    rig.finish(&journal);
}

#[test]
fn the_period_survives_recreating_the_display_session() {
    let Some((mut rig, journal)) = converged_rig() else {
        return;
    };
    assert_eq!(set_period(&mut rig, 1), ViewfinderCommandOutcome::Applied);
    // Окно потеряно и вернулось: сессия показа собирается заново, расписание — с нуля.
    assert!(rig.backend.detach().is_some(), "окно возвращено");
    rig.backend
        .attach(fake_surface(&journal, 2), SURFACE_SIZE)
        .expect("surface присоединяется заново");
    rig.run(30);
    let schedule = schedule_of(&mut rig);
    assert_eq!(
        schedule.every_n_frames, 1,
        "новая сессия взяла период из настроек видоискателя, а не из конфига (4): {schedule:?}"
    );
    assert!(
        schedule.requested >= 28 && schedule.skipped_by_period == 0,
        "после пересоздания статистика идёт на каждом кадре: {schedule:?}"
    );
    rig.finish(&journal);
}
