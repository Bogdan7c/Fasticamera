//! Тесты шага записи `video-budget` на «телефоне из кода»: [`Phone`] отвечает на команды шага так, как отвечает
//! настоящий (окно замера растёт, затвор переключается, маска появляется в статусе, файл попадает в журнал).
//! Проверяется порядок и измеренное, а не сам факт вызова.

use std::time::Duration;

use camera_contract::ids::LensFacing;
use camera_screen::ScreenAction;
use render_loop::path_timing::VideoPathTiming;
use render_loop::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork, VideoPathPhase};

use super::super::video_budget_measurement::RecordingLosses;
use super::super::video_budget_stabilizer::StabilizerReading;
use super::super::video_ui_smoke_steps_record::DUAL_CAM_MAX_FPS;
use super::super::video_ui_smoke_test_support::{armed_obs, catalog_with_two_x, probe};
use super::*;
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::camera_screen_source::ShutterActivity;

const SCREEN_OFF: SuppressibleGpuWork = SuppressibleGpuWork::ScreenPresentation;
const UI_OFF: SuppressibleGpuWork = SuppressibleGpuWork::UiOverlayDrawing;
/// Шаг времени «телефона» между тиками.
const TICK: Duration = Duration::from_millis(100);

/// Что шаг положил на тике, в порядке доставки.
#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Window,
    Mask(GpuWorkSuppression),
    Shutter,
    Other,
}

fn mask_of(works: &[SuppressibleGpuWork]) -> GpuWorkSuppression {
    works
        .iter()
        .fold(GpuWorkSuppression::NONE, |mask, work| mask.suppressing(*work))
}

fn settings(duration_ms: u64, early: &[SuppressibleGpuWork], full: &[SuppressibleGpuWork]) -> RecordSettings {
    RecordSettings {
        duration: Duration::from_millis(duration_ms),
        pre_record: Duration::ZERO,
        actions: Vec::new(),
        early_mask: mask_of(early),
        full_mask: mask_of(full),
        screen_presentation_inside_recording: full.contains(&SCREEN_OFF),
        acceptance: BudgetAcceptance::Enforce,
        max_fps: None,
    }
}

/// Телефон: наблюдение тика и его реакции на команды.
struct Phone {
    obs: TickObs,
    log: Vec<Sent>,
    /// Маска, которую рендер НЕ принимает (статус не меняется).
    ignores_masks: bool,
    shutter_taps: usize,
    /// Что рендер насчитал потерянным за запись (кладётся в счётчики на тике сохранения файла).
    lost_during_recording: u64,
    /// Накопленное за жизнь процесса до записи.
    lost_before_recording: u64,
    /// Сколько тиков рекордер простоял на паузе (доказательство, что тест проходил через настоящую паузу).
    paused_ticks: usize,
}

impl Phone {
    fn new() -> Self {
        let mut obs = armed_obs();
        obs.measure = Some(MeasureObs {
            timing: VideoPathTiming::default(),
            integrity: RenderRecordingIntegrity::default(),
            stabilizer: StabilizerReading::default(),
            denoiser: Default::default(),
            three_a: Default::default(),
            control: Default::default(),
            gpu_work_suppression: GpuWorkSuppression::NONE,
            late_latch: render_loop::config::LateLatchMode::Disabled,
        });
        obs.measure.as_mut().expect("measure").timing.window.number = 3;
        let mut phone = Self {
            obs,
            log: Vec::new(),
            ignores_masks: false,
            shutter_taps: 0,
            lost_during_recording: 0,
            lost_before_recording: 9,
            paused_ticks: 0,
        };
        phone.obs.engine.catalog = catalog_with_two_x();
        phone.set_lost(9);
        phone
    }

    fn measure(&mut self) -> &mut MeasureObs {
        self.obs.measure.as_mut().expect("measure")
    }

    fn set_lost(&mut self, lost: u64) {
        self.measure().integrity.camera_lost_frames = lost;
    }

    /// Один тик: шаг опрашивается, команды применяются к «телефону», время идёт.
    fn tick(&mut self, step: &mut BudgetRecord) -> Poll {
        let mut cmds = Cmds::default();
        let poll = step.poll(&self.obs, &mut cmds);
        for request in &cmds.render {
            match *request {
                RenderRequest::StartTimingWindow => {
                    self.log.push(Sent::Window);
                    self.measure().timing.window.number += 1;
                }
                RenderRequest::SuppressGpuWork(mask) => {
                    self.log.push(Sent::Mask(mask));
                    if !self.ignores_masks {
                        self.measure().gpu_work_suppression = mask;
                    }
                }
            }
        }
        for action in &cmds.actions {
            if matches!(action, ScreenAction::ShutterTapped { .. }) {
                self.log.push(Sent::Shutter);
                self.shutter_taps += 1;
                if self.shutter_taps == 1 {
                    self.start_recording();
                } else {
                    self.stop_recording();
                }
            } else {
                self.log.push(Sent::Other);
                self.react_to_action(action);
            }
        }
        if self.obs.screen.state.video_recorder_phase == VideoRecorderPhase::Paused {
            self.paused_ticks += 1;
        }
        self.obs.now += TICK;
        poll
    }

    /// Состояние рекордера, как его видит экран: «пишет» и вид состояния меняются вместе.
    fn set_recorder(&mut self, phase: VideoRecorderPhase) {
        self.obs.screen.state.video_recorder_phase = phase;
        self.obs.screen.state.video_recorder_recording = phase == VideoRecorderPhase::Recording;
    }

    /// Ответ «телефона» на нажатия действий записи: пауза переводит рекордер в `Paused` (он законно не пишет),
    /// фото попадает в журнал, зум достигает кнопки, переворот меняет сторону камеры.
    fn react_to_action(&mut self, action: &ScreenAction) {
        match action {
            ScreenAction::VideoPauseResumeTapped { .. } => {
                let paused = self.obs.screen.state.video_recorder_phase == VideoRecorderPhase::Recording;
                self.set_recorder(if paused {
                    VideoRecorderPhase::Paused
                } else {
                    VideoRecorderPhase::Recording
                });
                self.obs.screen.state.shutter_activity = if paused {
                    ShutterActivity::Paused
                } else {
                    ShutterActivity::Recording
                };
                self.obs.probe.as_mut().expect("probe").paused = paused;
            }
            ScreenAction::VideoStillShutterTapped { .. } => {
                let next = self.obs.still_uris.len() + 1;
                self.obs
                    .still_uris
                    .push(format!("content://media/external/images/media/{next}"));
            }
            ScreenAction::ZoomStopTapped { stop, .. } => {
                let group = self.obs.engine.catalog.back.as_ref().expect("задние камеры");
                self.obs.screen.state.zoom.ratio_milli = (group.stops[*stop].ratio.value() * 1000.0).round() as u32;
            }
            ScreenAction::FlipCameraRequested { .. } => {
                let facing = match self.obs.screen.state.zoom.facing {
                    LensFacing::Back => LensFacing::Front,
                    _ => LensFacing::Back,
                };
                self.obs.screen.state.zoom.facing = facing;
                self.obs.engine_facing = Some(facing);
            }
            _ => {}
        }
    }

    fn start_recording(&mut self) {
        self.obs.screen.video.accepted += 1;
        self.obs.screen.state.shutter_activity = ShutterActivity::Recording;
        self.set_recorder(VideoRecorderPhase::Recording);
        self.obs.probe = Some(probe(VideoPathPhase::Recording, 5));
    }

    fn stop_recording(&mut self) {
        self.obs.screen.state.shutter_activity = ShutterActivity::Idle;
        self.set_recorder(VideoRecorderPhase::Idle);
        self.obs.probe = Some(probe(VideoPathPhase::Armed, 5));
        self.obs
            .clip_uris
            .push("content://media/external/video/media/7".to_owned());
        let after = self.lost_before_recording + self.lost_during_recording;
        self.set_lost(after);
        self.measure().integrity.frames_composed = 3_600;
    }

    /// Тикает, пока шаг не вернёт не-`Wait`, но не больше `limit` тиков.
    fn run_until_decided(&mut self, step: &mut BudgetRecord, limit: usize) -> Poll {
        for _ in 0..limit {
            let poll = self.tick(step);
            if poll != Poll::Wait {
                return poll;
            }
        }
        Poll::Wait
    }
}

fn step_with(settings: RecordSettings) -> (BudgetRecord, MeasurementSlot) {
    let slot = MeasurementSlot::default();
    (BudgetRecord::new(settings, slot.clone()), slot)
}

fn shutter_positions(log: &[Sent]) -> Vec<usize> {
    log.iter()
        .enumerate()
        .filter_map(|(index, sent)| (*sent == Sent::Shutter).then_some(index))
        .collect()
}

#[test]
fn the_measurement_window_starts_and_is_confirmed_before_record_is_pressed() {
    let (mut step, _slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    let window_before = phone.measure().timing.window.number;

    for _ in 0..40 {
        phone.tick(&mut step);
    }

    let window_index = phone
        .log
        .iter()
        .position(|sent| *sent == Sent::Window)
        .expect("окно начато");
    let record_index = phone
        .log
        .iter()
        .position(|sent| *sent == Sent::Shutter)
        .expect("Record нажат");
    assert!(
        window_index < record_index,
        "окно обязано начаться до Record: {:?}",
        phone.log
    );
    assert_eq!(
        phone.measure().timing.window.number,
        window_before + 1,
        "окно начато ровно один раз до записи"
    );
}

#[test]
fn record_waits_while_the_render_status_does_not_confirm_the_new_window() {
    let (mut step, _slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    // Рендер «глохнет»: команда начала окна уходит, а номер окна в статусе не растёт.
    let mut frozen_window = phone.measure().timing.window.number;
    for _ in 0..30 {
        let mut cmds = Cmds::default();
        step.poll(&phone.obs, &mut cmds);
        phone.measure().timing.window.number = frozen_window;
        assert!(
            cmds.actions.is_empty(),
            "Record нажат без подтверждения окна: {:?}",
            cmds.actions
        );
        phone.obs.now += TICK;
    }
    assert!(!phone.log.contains(&Sent::Shutter));
    frozen_window += 1;
    phone.measure().timing.window.number = frozen_window;
    // Окно подтверждено — Record нажимается в ближайшие тики.
    let poll = phone.run_until_decided(&mut step, 3);
    assert_eq!(poll, Poll::Wait);
    assert_eq!(phone.shutter_taps, 1, "после подтверждения окна Record нажат");
}

#[test]
fn losses_are_counted_from_the_press_of_record_not_from_the_start_of_the_scenario() {
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    phone.lost_before_recording = 9;
    phone.lost_during_recording = 6;

    // Накопленное ДО записи растёт и на подготовительных тиках: на базу влиять не должно.
    for tick in 0..60 {
        let before_press = phone.shutter_taps == 0;
        if before_press {
            let grown = 9 + tick.min(20);
            phone.lost_before_recording = grown;
            phone.set_lost(grown);
        }
        let poll = phone.tick(&mut step);
        if matches!(poll, Poll::Done(_) | Poll::Fail(_)) {
            assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
            break;
        }
    }

    let measurement = slot.take().expect("шаг положил итог");
    let losses = RecordingLosses::between(&measurement.integrity_before, &measurement.integrity_after);
    assert_eq!(losses.camera_lost_frames, 6, "потери записи, без накопленных до Record");
    assert_eq!(losses.frames_composed, 3_600);
    assert!(
        measurement.integrity_before.camera_lost_frames >= 9,
        "база взята в тик нажатия Record, а не раньше или позже"
    );
}

#[test]
fn the_recording_is_held_for_the_planned_time_by_the_clock_before_stop_is_pressed() {
    let (mut step, slot) = step_with(settings(3_000, &[], &[]));
    let mut phone = Phone::new();

    let poll = phone.run_until_decided(&mut step, 200);

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    let measurement = slot.take().expect("итог");
    assert!(
        measurement.recorded_ms >= 3_000 && measurement.recorded_ms < 3_000 + 2 * TICK.as_millis() as u64,
        "записано {} мс при плане 3000",
        measurement.recorded_ms
    );
    assert_eq!(shutter_positions(&phone.log).len(), 2, "один Record и один стоп");
    assert_eq!(measurement.stream_fps, Some(60));
    assert_eq!(measurement.session_fps, Some(60.0));
    assert_eq!(step.clips().len(), 1);
    assert_eq!(step.clips()[0].uri, "content://media/external/video/media/7");
}

#[test]
fn the_recording_stage_gets_the_duration_plus_the_usual_wait_and_every_other_stage_only_the_usual() {
    let (mut step, _slot) = step_with(settings(60_000, &[], &[]));
    let mut phone = Phone::new();
    assert_eq!(step.stage_timeout(), STAGE_TIMEOUT, "до записи — обычные 20 секунд");

    let mut hold_timeout = None;
    for _ in 0..40 {
        phone.tick(&mut step);
        if step.stage() == "Hold" {
            hold_timeout = Some(step.stage_timeout());
            break;
        }
    }

    assert_eq!(hold_timeout, Some(Duration::from_secs(60) + STAGE_TIMEOUT));
}

#[test]
fn a_recording_that_dies_while_held_fails_the_step_with_a_reason_instead_of_waiting_for_the_timeout() {
    let (mut step, slot) = step_with(settings(30_000, &[], &[]));
    let mut phone = Phone::new();
    for _ in 0..40 {
        phone.tick(&mut step);
        if step.stage() == "Hold" {
            break;
        }
    }
    assert_eq!(step.stage(), "Hold");

    phone.set_recorder(VideoRecorderPhase::Idle);
    let poll = phone.tick(&mut step);

    match poll {
        Poll::Fail(reason) => assert!(reason.contains("запись оборвалась"), "{reason}"),
        other => panic!("ожидался провал, а не {other:?}"),
    }
    assert!(slot.take().is_none(), "оборванная запись итога не оставляет");
}

#[test]
fn without_a_render_snapshot_the_step_waits_and_presses_nothing() {
    let (mut step, _slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    phone.obs.measure = None;

    for _ in 0..10 {
        let mut cmds = Cmds::default();
        assert_eq!(step.poll(&phone.obs, &mut cmds), Poll::Wait);
        assert!(cmds.actions.is_empty() && cmds.render.is_empty());
    }
}

#[test]
fn a_mask_without_screen_presentation_is_applied_and_confirmed_before_the_window_and_stays_for_the_recording() {
    let (mut step, slot) = step_with(settings(1_000, &[UI_OFF], &[UI_OFF]));
    let mut phone = Phone::new();

    let poll = phone.run_until_decided(&mut step, 200);

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    let mask_at = phone
        .log
        .iter()
        .position(|s| *s == Sent::Mask(mask_of(&[UI_OFF])))
        .expect("маска послана");
    let window_at = phone.log.iter().position(|s| *s == Sent::Window).expect("окно начато");
    let record_at = phone.log.iter().position(|s| *s == Sent::Shutter).expect("Record");
    assert!(mask_at < window_at && window_at < record_at, "{:?}", phone.log);
    let measurement = slot.take().expect("итог");
    assert_eq!(measurement.gpu_work_suppression_at_stop, mask_of(&[UI_OFF]));
    assert!(measurement.suppression_confirmed);
}

#[test]
fn screen_presentation_is_suppressed_only_inside_the_recording_with_a_fresh_window_and_lifted_before_stop() {
    let (mut step, slot) = step_with(settings(1_000, &[UI_OFF], &[UI_OFF, SCREEN_OFF]));
    let mut phone = Phone::new();

    let poll = phone.run_until_decided(&mut step, 300);

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    let early = Sent::Mask(mask_of(&[UI_OFF]));
    let full = Sent::Mask(mask_of(&[UI_OFF, SCREEN_OFF]));
    let shutters = shutter_positions(&phone.log);
    let (record_at, stop_at) = (shutters[0], shutters[1]);
    let full_at = phone.log.iter().position(|s| *s == full).expect("полная маска послана");
    assert!(
        full_at > record_at,
        "показ экрана подавляется только ПОСЛЕ старта записи: {:?}",
        phone.log
    );
    let windows: Vec<usize> = phone
        .log
        .iter()
        .enumerate()
        .filter_map(|(index, sent)| (*sent == Sent::Window).then_some(index))
        .collect();
    assert_eq!(
        windows.len(),
        2,
        "окно начато заново, когда маска вступила: {:?}",
        phone.log
    );
    assert!(
        windows[0] < record_at && windows[1] > full_at && windows[1] < stop_at,
        "{:?}",
        phone.log
    );
    let lift_at = phone.log.iter().rposition(|s| *s == early).expect("маска снята");
    assert!(
        lift_at > full_at && lift_at < stop_at,
        "показ экрана возвращён ДО стопа: {:?}",
        phone.log
    );
    let measurement = slot.take().expect("итог");
    assert_eq!(
        measurement.gpu_work_suppression_at_stop,
        mask_of(&[UI_OFF, SCREEN_OFF]),
        "сводки сняты, пока полная маска ещё действует"
    );
}

#[test]
fn stop_is_not_pressed_until_the_render_status_shows_the_screen_back() {
    let (mut step, _slot) = step_with(settings(1_000, &[UI_OFF], &[UI_OFF, SCREEN_OFF]));
    let mut phone = Phone::new();
    // Дойти до подъёма маски.
    for _ in 0..200 {
        phone.tick(&mut step);
        if phone.log.iter().filter(|s| matches!(s, Sent::Mask(_))).count() == 3 {
            break;
        }
    }
    // Снятие послано, но статус остаётся прежним: стоп не нажимается.
    phone.ignores_masks = true;
    phone.measure().gpu_work_suppression = mask_of(&[UI_OFF, SCREEN_OFF]);
    for _ in 0..10 {
        phone.tick(&mut step);
    }

    assert_eq!(
        phone.shutter_taps, 1,
        "экран подавлен — нажатие стопа до него не дошло бы"
    );
}

#[test]
fn an_unconfirmed_mask_fails_enforce_with_the_observed_mask_in_the_reason() {
    let (mut step, _slot) = step_with(settings(1_000, &[UI_OFF], &[UI_OFF]));
    let mut phone = Phone::new();
    phone.ignores_masks = true;

    let poll = phone.run_until_decided(&mut step, 100);

    match poll {
        Poll::Fail(reason) => {
            assert!(reason.contains("не подтвердил маску"), "{reason}");
            assert!(reason.contains("действует"), "{reason}");
        }
        other => panic!("ожидался провал, а не {other:?}"),
    }
    assert_eq!(phone.shutter_taps, 0, "с неподтверждённой маской запись не начинается");
}

#[test]
fn an_unconfirmed_mask_in_measure_only_goes_on_and_the_measurement_says_it_was_not_applied() {
    let mut measure_only = settings(1_000, &[UI_OFF], &[UI_OFF]);
    measure_only.acceptance = BudgetAcceptance::MeasureOnly;
    let (mut step, slot) = step_with(measure_only);
    let mut phone = Phone::new();
    phone.ignores_masks = true;

    let poll = phone.run_until_decided(&mut step, 300);

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    let measurement = slot.take().expect("итог");
    assert!(!measurement.suppression_confirmed);
    assert_eq!(measurement.warnings.len(), 1, "{:?}", measurement.warnings);
    assert!(measurement.warnings[0].contains("не подтвердил маску"));
    assert!(measurement.gpu_work_suppression_at_stop.is_none());
}

#[test]
fn the_actions_run_inside_the_recording_in_plan_order_and_each_leaves_a_record() {
    let mut with_actions = settings(8_000, &[], &[]);
    with_actions.actions = vec![BudgetAction::Still, BudgetAction::PauseResume];
    let (mut step, slot) = step_with(with_actions);
    let mut phone = Phone::new();

    // Телефон отвечает на фото и паузу так, как отвечает настоящий.
    let mut poll = Poll::Wait;
    for _ in 0..400 {
        let mut cmds = Cmds::default();
        poll = step.poll(&phone.obs, &mut cmds);
        for request in &cmds.render {
            if *request == RenderRequest::StartTimingWindow {
                phone.measure().timing.window.number += 1;
            }
        }
        for action in &cmds.actions {
            match action {
                ScreenAction::ShutterTapped { .. } => {
                    phone.shutter_taps += 1;
                    if phone.shutter_taps == 1 {
                        phone.start_recording();
                    } else {
                        phone.stop_recording();
                    }
                }
                ScreenAction::VideoStillShutterTapped { .. } => {
                    phone
                        .obs
                        .still_uris
                        .push("content://media/external/images/media/3".to_owned());
                }
                ScreenAction::VideoPauseResumeTapped { .. } => {
                    let paused = phone.obs.screen.state.shutter_activity != ShutterActivity::Paused;
                    phone.obs.screen.state.shutter_activity = if paused {
                        ShutterActivity::Paused
                    } else {
                        ShutterActivity::Recording
                    };
                    phone.obs.probe.as_mut().expect("probe").paused = paused;
                }
                other => panic!("лишняя команда экрана {other:?}"),
            }
        }
        phone.obs.now += TICK;
        if poll != Poll::Wait {
            break;
        }
    }

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    let measurement = slot.take().expect("итог");
    let done: Vec<BudgetAction> = measurement.actions.iter().map(|record| record.action).collect();
    assert_eq!(done, [BudgetAction::Still, BudgetAction::PauseResume], "порядок плана");
    // Расписание: 1/3 и 2/3 от 8 секунд; действие начинается не раньше срока.
    assert!(
        measurement.actions[0].started_at_ms >= 2_666,
        "{:?}",
        measurement.actions
    );
    assert!(
        measurement.actions[1].started_at_ms >= 5_333,
        "{:?}",
        measurement.actions
    );
    assert!(
        measurement.actions[1].took_ms >= 450,
        "пауза держалась положенное время"
    );
    assert!(
        measurement
            .actions
            .iter()
            .all(|record| record.started_at_ms + record.took_ms <= measurement.recorded_ms),
        "все действия внутри записи"
    );
}

#[test]
fn dual_cam_plans_cap_the_expected_file_frequency() {
    let slot = MeasurementSlot::default();
    let plan = VideoBudgetPlan {
        dual_cam: true,
        ..VideoBudgetPlan::default()
    };

    let settings = RecordSettings::of(&plan);

    assert_eq!(settings.max_fps, Some(DUAL_CAM_MAX_FPS));
    assert_eq!(RecordSettings::of(&VideoBudgetPlan::default()).max_fps, None);
    drop(slot);
}

/// Настройки записи с действиями: полная запись `duration_ms` без подавления работ GPU.
fn settings_with_actions(duration_ms: u64, actions: &[BudgetAction]) -> RecordSettings {
    RecordSettings {
        actions: actions.to_vec(),
        ..settings(duration_ms, &[], &[])
    }
}

/// Доводит шаг до `Hold`, чтобы дальше проверять поведение посреди записи.
fn phone_in_hold(step: &mut BudgetRecord) -> Phone {
    let mut phone = Phone::new();
    for _ in 0..40 {
        phone.tick(step);
        if step.stage() == "Hold" {
            return phone;
        }
    }
    panic!("шаг не дошёл до Hold: {}", step.stage());
}

#[test]
fn a_recording_with_a_pause_goes_through_the_paused_recorder_to_the_stop_and_the_saved_file() {
    let (mut step, slot) = step_with(settings_with_actions(4_000, &[BudgetAction::PauseResume]));
    let mut phone = Phone::new();

    let poll = phone.run_until_decided(&mut step, 300);

    assert!(
        matches!(poll, Poll::Done(_)),
        "пауза не обрыв, шаг обязан дойти до файла: {poll:?}"
    );
    assert!(
        phone.paused_ticks > 0,
        "рекордер действительно стоял на паузе, иначе тест ничего не доказывает"
    );
    let measurement = slot.take().expect("итог записи");
    assert_eq!(measurement.actions.len(), 1);
    assert_eq!(measurement.actions[0].action, BudgetAction::PauseResume);
    assert_eq!(step.clips().len(), 1, "файл сохранён");
}

#[test]
fn a_recording_with_pause_still_and_zoom_reaches_the_stop_and_the_saved_file() {
    let actions = [BudgetAction::PauseResume, BudgetAction::Still, BudgetAction::Zoom];
    let (mut step, slot) = step_with(settings_with_actions(8_000, &actions));
    let mut phone = Phone::new();

    let poll = phone.run_until_decided(&mut step, 600);

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    assert!(phone.paused_ticks > 0);
    let measurement = slot.take().expect("итог записи");
    let done: Vec<_> = measurement.actions.iter().map(|record| record.action).collect();
    assert_eq!(done, actions, "все три действия выполнены в порядке плана");
    assert_eq!(phone.obs.still_uris.len(), 1, "фото сохранено");
    assert_eq!(step.clips().len(), 1);
}

#[test]
fn flipping_to_the_front_camera_and_back_does_not_look_like_a_broken_recording() {
    let (mut step, slot) = step_with(settings_with_actions(6_000, &[BudgetAction::FlipFront]));
    let mut phone = Phone::new();

    let poll = phone.run_until_decided(&mut step, 400);

    assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
    assert_eq!(slot.take().expect("итог").actions[0].action, BudgetAction::FlipFront);
}

#[test]
fn a_real_break_during_a_pause_still_fails_with_a_reason_and_leaves_no_measurement() {
    for broken in [
        VideoRecorderPhase::Idle,
        VideoRecorderPhase::Stopping,
        VideoRecorderPhase::Failed,
    ] {
        let (mut step, slot) = step_with(settings_with_actions(4_000, &[BudgetAction::PauseResume]));
        let mut phone = phone_in_hold(&mut step);
        // Доходим до паузы: рекордер стоит на Paused.
        let mut ticks = 0;
        while phone.obs.screen.state.video_recorder_phase != VideoRecorderPhase::Paused {
            assert!(phone.tick(&mut step) == Poll::Wait, "шаг решился до паузы");
            ticks += 1;
            assert!(ticks < 200, "пауза не наступила");
        }

        phone.set_recorder(broken);
        let poll = phone.tick(&mut step);

        match poll {
            Poll::Fail(reason) => assert!(reason.contains("запись оборвалась"), "{broken:?}: {reason}"),
            other => panic!("{broken:?}: ожидался провал, а не {other:?}"),
        }
        assert!(
            slot.take().is_none(),
            "{broken:?}: оборванная запись итога не оставляет"
        );
    }
}

#[test]
fn a_pause_that_the_scenario_did_not_ask_for_fails_instead_of_being_waited_out() {
    let (mut step, _slot) = step_with(settings(30_000, &[], &[]));
    let mut phone = phone_in_hold(&mut step);

    phone.set_recorder(VideoRecorderPhase::Paused);
    let poll = phone.tick(&mut step);

    match poll {
        Poll::Fail(reason) => assert!(reason.contains("паузе, которую сценарий не просил"), "{reason}"),
        other => panic!("ожидался провал, а не {other:?}"),
    }
}

// Тесты раздела `stabilizer` (снимки счётчиков на нажатии Record, перед Stop и на сохранении файла) — отдельным файлом,
// чтобы этот не перерос предел размера модуля.
#[path = "video_budget_record_stabilizer_tests.rs"]
mod stabilizer;

// Тесты раздела `three_a` (те же три снимка, что у `stabilizer`) — отдельным файлом (предел размера модуля).
#[path = "video_budget_record_three_a_tests.rs"]
mod three_a;

// Тесты паузы перед нажатием `Record` (`pre_record_ms` плана) — отдельным файлом (предел размера модуля).
#[path = "video_budget_record_pre_record_tests.rs"]
mod pre_record;

// Тесты раздела `denoiser` (те же три снимка, что у `stabilizer`) — отдельным файлом (предел размера модуля).
#[path = "video_budget_record_denoiser_tests.rs"]
mod denoiser;
