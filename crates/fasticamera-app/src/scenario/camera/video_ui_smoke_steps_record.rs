//! Шаги сценария `video`, которые пишут ролики: `SDR` с паузой/фото/зумом, `LOG + WAV .mov`, переворот на
//! фронталку В ХОДЕ записи и `Dual-Cam` с жестами по карточке PiP.
//!
//! Ни один шаг не считает себя пройденным сам: «Done» отдаётся, когда наблюдение подтвердило результат (счётчики
//! рекордера, фаза видеопути рендера, журнал файлов, состояние карточки PiP). Подробности — в `video_ui_smoke_steps`.

use std::time::{Duration, Instant};

use camera_contract::ids::LensFacing;
use camera_screen::ScreenAction;
use camera_screen::modes::CaptureMode;
use shell_contract::touch::TouchPhase;
use video_contract::{DualCamToggle, DualCamWindowSource, VideoFps};

use super::video_ui_smoke_clips::ClipRecord;
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_stage_text::{
    StillZoomExpectation, pause_state_missing, recording_start_missing, saved_clip_missing, stage_line,
    still_and_zoom_missing,
};
use super::video_ui_smoke_steps::{
    ClipRun, Cmds, PIP_MIN_MOVE_FRACTION, Poll, SmokeStep, TOUCH_STEP_GAP, need_probe, need_ui, zoom_reached,
};
use super::video_ui_smoke_steps_settings::SettingsDriver;
use super::zoom_plan::nearest_stop;
use crate::camera_screen_source::{ModeKind, ShutterActivity};

/// Сколько держим запись до паузы.
const HOLD_BEFORE_PAUSE: Duration = Duration::from_millis(700);
/// Сколько держим паузу, прежде чем продолжить.
const PAUSE_HOLD: Duration = Duration::from_millis(450);
/// Сколько пишем после фото и зума, прежде чем остановить.
const HOLD_AFTER_STILL: Duration = Duration::from_millis(1000);
/// Сколько пишем обычный короткий ролик.
const SHORT_CLIP_HOLD: Duration = Duration::from_millis(1200);
/// Сколько пишем на фронталке, чтобы счётчик удвоенных кадров успел вырасти.
pub const FRONT_HOLD: Duration = Duration::from_millis(1500);
/// Целевой зум шага записи: кнопка ленты `2×` (цифровой кроп основной камеры, объектив не меняется).
pub const ZOOM_TARGET_RATIO: f32 = 2.0;
/// Потолок частоты файла `Dual-Cam` (решение: `24/30 fps` при любом разрешении).
pub const DUAL_CAM_MAX_FPS: u32 = 30;
/// Куда тащим карточку PiP: сдвиг центра как доля поверхности (влево и вниз).
const PIP_DRAG_DELTA: (f64, f64) = (-0.45, 0.40);
/// Сколько промежуточных точек у перетаскивания.
const PIP_DRAG_STEPS: u32 = 6;

/// Интервал между образцами жеста: один образец на тик, не чаще [`TOUCH_STEP_GAP`].
#[derive(Debug, Default)]
struct TouchPacer {
    last: Option<Instant>,
}

impl TouchPacer {
    fn ready(&mut self, now: Instant) -> bool {
        let due = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= TOUCH_STEP_GAP);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// Запись давно идёт и ещё держится (нужно для «подержать»).
fn held(run: &ClipRun, now: Instant, hold: Duration) -> bool {
    run.recorded_for(now) >= hold
}

/// Шаг 3: `SDR`: старт → пауза → продолжить → фото из записи + зум → стоп. Файл сохранён.
pub struct RecordSdrPauseStill {
    run: ClipRun,
    stage: SdrStage,
    paused_at: Option<Instant>,
    /// Когда закончились фото и зум: от этого момента держим запись перед остановом.
    held_since: Option<Instant>,
    still_before: usize,
    zoom_before_milli: u32,
    zoom_target_milli: u32,
    clip: Option<ClipRecord>,
    /// Чего не хватило на прошлом тике: уходит в `stage()` и в причину таймаута.
    missing: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SdrStage {
    Press,
    WaitStart,
    HoldBeforePause,
    WaitPaused,
    WaitResumed,
    WaitStillAndZoom,
    HoldBeforeStop,
    WaitSaved,
}

impl RecordSdrPauseStill {
    pub fn new() -> Self {
        Self {
            run: ClipRun::new("record_sdr_pause_still_zoom"),
            stage: SdrStage::Press,
            paused_at: None,
            held_since: None,
            still_before: 0,
            zoom_before_milli: 0,
            zoom_target_milli: 0,
            clip: None,
            missing: None,
        }
    }

    /// Чего не хватает стадии (`None` — стадия держит время).
    fn missing_now(&self, obs: &TickObs) -> Option<String> {
        match self.stage {
            SdrStage::Press => Some("путь ещё не взведён под план или видоискатель не живой".to_owned()),
            SdrStage::WaitStart => recording_start_missing(obs),
            SdrStage::WaitPaused => pause_state_missing(obs, true),
            SdrStage::WaitResumed => pause_state_missing(obs, false),
            SdrStage::WaitStillAndZoom => still_and_zoom_missing(
                StillZoomExpectation {
                    stills_before: self.still_before,
                    zoom_before_milli: self.zoom_before_milli,
                    zoom_target_milli: self.zoom_target_milli,
                },
                obs.still_uris.len(),
                obs.screen.state.zoom,
                zoom_reached(self.zoom_before_milli, self.zoom_target_milli, obs.screen.state.zoom),
                obs.probe.as_ref().and_then(|probe| probe.capture_still.as_ref()),
            ),
            SdrStage::WaitSaved => saved_clip_missing(obs, self.run.clips_before()),
            SdrStage::HoldBeforePause | SdrStage::HoldBeforeStop => None,
        }
    }
}

impl SmokeStep for RecordSdrPauseStill {
    fn name(&self) -> &'static str {
        "record_sdr_pause_still_zoom"
    }

    fn stage(&self) -> String {
        stage_line(self.stage, self.missing.as_deref())
    }

    fn clips(&self) -> Vec<ClipRecord> {
        self.clip.iter().cloned().collect()
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        let state = &obs.screen.state;
        match self.stage {
            SdrStage::Press => match self.run.press_when_armed(obs, cmds, None) {
                Ok(true) => self.stage = SdrStage::WaitStart,
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            SdrStage::WaitStart => match self.run.recording_started(obs) {
                Ok(true) => self.stage = SdrStage::HoldBeforePause,
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            SdrStage::HoldBeforePause => {
                if held(&self.run, obs.now, HOLD_BEFORE_PAUSE) {
                    cmds.actions.push(ScreenAction::VideoPauseResumeTapped { at: obs.ts });
                    self.stage = SdrStage::WaitPaused;
                }
            }
            SdrStage::WaitPaused => {
                let probe_paused = obs.probe.as_ref().is_some_and(|probe| probe.paused);
                if state.shutter_activity == ShutterActivity::Paused && probe_paused {
                    let since = *self.paused_at.get_or_insert(obs.now);
                    if obs.now.saturating_duration_since(since) >= PAUSE_HOLD {
                        cmds.actions.push(ScreenAction::VideoPauseResumeTapped { at: obs.ts });
                        self.stage = SdrStage::WaitResumed;
                    }
                }
            }
            SdrStage::WaitResumed => {
                let probe_running = obs.probe.as_ref().is_some_and(|probe| !probe.paused);
                if state.shutter_activity == ShutterActivity::Recording && probe_running {
                    let Some(group) = obs.engine.catalog.back.as_ref() else {
                        return Poll::Fail("в каталоге зума нет задних камер".to_owned());
                    };
                    let Some((index, _)) = nearest_stop(group, ZOOM_TARGET_RATIO) else {
                        return Poll::Fail(format!("на ленте зума нет кнопки {ZOOM_TARGET_RATIO}×"));
                    };
                    self.zoom_before_milli = state.zoom.ratio_milli;
                    self.zoom_target_milli = (f64::from(group.stops[index].ratio.value()) * 1000.0).round() as u32;
                    self.still_before = obs.still_uris.len();
                    cmds.actions.push(ScreenAction::VideoStillShutterTapped { at: obs.ts });
                    cmds.actions.push(ScreenAction::ZoomStopTapped {
                        stop: index,
                        at: obs.ts,
                    });
                    self.stage = SdrStage::WaitStillAndZoom;
                }
            }
            SdrStage::WaitStillAndZoom => {
                let still_saved = obs.still_uris.len() > self.still_before;
                let zoom_done = zoom_reached(self.zoom_before_milli, self.zoom_target_milli, state.zoom);
                if still_saved && zoom_done {
                    self.held_since = Some(obs.now);
                    self.stage = SdrStage::HoldBeforeStop;
                }
            }
            SdrStage::HoldBeforeStop => {
                // Подержим запись после фото и зума: файл должен вобрать и то и другое.
                let since = self.held_since.unwrap_or(obs.now);
                if obs.now.saturating_duration_since(since) >= HOLD_AFTER_STILL {
                    self.run.press_stop(obs, cmds);
                    self.stage = SdrStage::WaitSaved;
                }
            }
            SdrStage::WaitSaved => {
                if let Some(clip) = self.run.saved_clip(obs) {
                    let detail = format!(
                        "файл сохранён ({}), пауза+продолжить, новое фото ({} -> {}), зум {} -> {}‰",
                        clip.uri,
                        self.still_before,
                        obs.still_uris.len(),
                        self.zoom_before_milli,
                        state.zoom.ratio_milli
                    );
                    self.clip = Some(clip);
                    return Poll::Done(detail);
                }
            }
        }
        self.missing = self.missing_now(obs);
        Poll::Wait
    }
}

/// Шаг 5: запись `LOG + View Assist + WAV 24` → `.mov` с `pcm_s24le`.
pub struct RecordLogWavMov {
    run: ClipRun,
    stage: ShortStage,
    clip: Option<ClipRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortStage {
    Press,
    WaitStart,
    Hold,
    WaitSaved,
}

impl RecordLogWavMov {
    pub fn new() -> Self {
        Self {
            run: ClipRun::new("record_log_wav_mov"),
            stage: ShortStage::Press,
            clip: None,
        }
    }
}

impl SmokeStep for RecordLogWavMov {
    fn name(&self) -> &'static str {
        "record_log_wav_mov"
    }

    fn stage(&self) -> String {
        format!("{:?}", self.stage)
    }

    fn clips(&self) -> Vec<ClipRecord> {
        self.clip.iter().cloned().collect()
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.stage {
            ShortStage::Press => {
                // План проверяется ДО нажатия: иначе файл «подтвердил бы» чужие настройки.
                let planned = need_ui(obs).and_then(|ui| {
                    use video_contract::{AudioFormat, PcmBitDepth, VideoColorProfile, ViewAssistMode};
                    let wav24 = ui.live.audio.format
                        == AudioFormat::WavLpcm {
                            bits: PcmBitDepth::Bits24,
                        };
                    if ui.live.color == VideoColorProfile::LogAcescct
                        && ui.live.view_assist == ViewAssistMode::Rec709Preview
                        && wav24
                    {
                        Ok(())
                    } else {
                        Err(format!(
                            "живые настройки не LOG+ViewAssist+WAV24: color={:?}, view_assist={:?}, audio={:?}",
                            ui.live.color, ui.live.view_assist, ui.live.audio.format
                        ))
                    }
                });
                if let Err(reason) = planned {
                    return Poll::Fail(reason);
                }
                match self.run.press_when_armed(obs, cmds, None) {
                    Ok(true) => self.stage = ShortStage::WaitStart,
                    Ok(false) => {}
                    Err(reason) => return Poll::Fail(reason),
                }
            }
            ShortStage::WaitStart => match self.run.recording_started(obs) {
                Ok(true) => self.stage = ShortStage::Hold,
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            ShortStage::Hold => {
                if held(&self.run, obs.now, SHORT_CLIP_HOLD) {
                    self.run.press_stop(obs, cmds);
                    self.stage = ShortStage::WaitSaved;
                }
            }
            ShortStage::WaitSaved => {
                if let Some(clip) = self.run.saved_clip(obs) {
                    let detail = format!("LOG+View Assist+WAV24 записаны: {}", clip.uri);
                    self.clip = Some(clip);
                    return Poll::Done(detail);
                }
            }
        }
        Poll::Wait
    }
}

/// Шаг 6: запись на задней при 60 к/с, переворот на фронталку ПРЯМО В ЗАПИСИ, возврат и стоп.
///
/// Доказательство: запись не прерывалась, `front_doubled_frames` вырос (фронталка 30 пишется в 60-файл
/// дважды), плашка показывает откат частоты, файл сохранён с частотой плана (60).
pub struct FrontFlipRecord {
    restore: SettingsDriver,
    run: ClipRun,
    stage: FlipStage,
    doubled_before: u64,
    front_since: Option<Instant>,
    clip: Option<ClipRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlipStage {
    RestoreSdrAac,
    Press,
    WaitStart,
    HoldRear,
    WaitFront,
    HoldFront,
    WaitBack,
    WaitSaved,
}

impl FrontFlipRecord {
    pub fn new() -> Self {
        Self {
            restore: SettingsDriver::sdr_aac_restore(),
            run: ClipRun::new("front_flip_record_60"),
            stage: FlipStage::RestoreSdrAac,
            doubled_before: 0,
            front_since: None,
            clip: None,
        }
    }

    fn still_recording(obs: &TickObs) -> bool {
        obs.screen.state.shutter_activity == ShutterActivity::Recording && obs.screen.state.video_recorder_recording
    }
}

impl SmokeStep for FrontFlipRecord {
    fn name(&self) -> &'static str {
        "front_flip_record_60"
    }

    fn stage(&self) -> String {
        match self.stage {
            FlipStage::RestoreSdrAac => format!("{:?} {}", self.stage, self.restore.position()),
            other => format!("{other:?}"),
        }
    }

    fn clips(&self) -> Vec<ClipRecord> {
        self.clip.iter().cloned().collect()
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.stage {
            FlipStage::RestoreSdrAac => match self.restore.poll(obs, cmds) {
                Err(reason) => return Poll::Fail(reason),
                Ok(true) => self.stage = FlipStage::Press,
                Ok(false) => {}
            },
            FlipStage::Press => {
                let ui = match need_ui(obs) {
                    Ok(ui) => ui,
                    Err(reason) => return Poll::Fail(reason),
                };
                if ui.live.fps != VideoFps::Fps60 {
                    return Poll::Fail(format!(
                        "в плане нет 60 к/с (fps={:?}): переворот в 60-файле не проверить",
                        ui.live.fps
                    ));
                }
                match self.run.press_when_armed(obs, cmds, None) {
                    Ok(true) => self.stage = FlipStage::WaitStart,
                    Ok(false) => {}
                    Err(reason) => return Poll::Fail(reason),
                }
            }
            FlipStage::WaitStart => match self.run.recording_started(obs) {
                Ok(true) => self.stage = FlipStage::HoldRear,
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            FlipStage::HoldRear => {
                if held(&self.run, obs.now, HOLD_BEFORE_PAUSE) {
                    let probe = match need_probe(obs) {
                        Ok(probe) => probe,
                        Err(reason) => return Poll::Fail(reason),
                    };
                    self.doubled_before = probe.front_doubled_frames;
                    cmds.actions.push(ScreenAction::FlipCameraRequested { at: obs.ts });
                    self.stage = FlipStage::WaitFront;
                }
            }
            FlipStage::WaitFront => {
                let on_front =
                    obs.screen.state.zoom.facing == LensFacing::Front && obs.engine_facing == Some(LensFacing::Front);
                if on_front {
                    if !Self::still_recording(obs) {
                        return Poll::Fail("переворот на фронталку остановил запись".to_owned());
                    }
                    self.front_since = Some(obs.now);
                    self.stage = FlipStage::HoldFront;
                }
            }
            FlipStage::HoldFront => {
                if !Self::still_recording(obs) {
                    return Poll::Fail("запись прервалась на фронталке".to_owned());
                }
                let since = self.front_since.unwrap_or(obs.now);
                if obs.now.saturating_duration_since(since) < FRONT_HOLD {
                    return Poll::Wait;
                }
                let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
                    (Ok(ui), Ok(probe)) => (ui, probe),
                    (Err(reason), _) | (_, Err(reason)) => return Poll::Fail(reason),
                };
                if probe.front_doubled_frames <= self.doubled_before {
                    // Кадры фронталки ещё не удвоены: ждём (таймаут стадии провалит шаг).
                    return Poll::Wait;
                }
                if ui.pill.fps_clamped_from != Some(VideoFps::Fps60) {
                    return Poll::Fail(format!(
                        "плашка не показывает откат 60 -> 30 на фронталке: fps_clamped_from={:?}, подпись «{}»",
                        ui.pill.fps_clamped_from, ui.pill.format_label
                    ));
                }
                cmds.actions.push(ScreenAction::FlipCameraRequested { at: obs.ts });
                self.stage = FlipStage::WaitBack;
            }
            FlipStage::WaitBack => {
                let on_back =
                    obs.screen.state.zoom.facing == LensFacing::Back && obs.engine_facing == Some(LensFacing::Back);
                if on_back {
                    if !Self::still_recording(obs) {
                        return Poll::Fail("возврат на заднюю остановил запись".to_owned());
                    }
                    self.run.press_stop(obs, cmds);
                    self.stage = FlipStage::WaitSaved;
                }
            }
            FlipStage::WaitSaved => {
                if let Some(clip) = self.run.saved_clip(obs) {
                    let doubled = obs.probe.as_ref().map_or(0, |probe| probe.front_doubled_frames);
                    let detail = format!(
                        "переворот в записи: удвоено кадров фронталки +{}, файл {}",
                        doubled.saturating_sub(self.doubled_before),
                        clip.uri
                    );
                    self.clip = Some(clip);
                    return Poll::Done(detail);
                }
            }
        }
        Poll::Wait
    }
}

/// Шаг 7: `Dual-Cam`: включение кнопкой верхней панели, настоящее перетаскивание карточки пальцем, двойной тап
/// (обмен камер), запись ≤ 30 к/с, выключение, возврат в `PHOTO`.
pub struct DualCamPip {
    run: ClipRun,
    stage: DualStage,
    pacer: TouchPacer,
    drag_index: u32,
    center_before: Option<(f32, f32)>,
    drag_origin: Option<(f64, f64)>,
    source_before: Option<DualCamWindowSource>,
    taps_sent: u8,
    clip: Option<ClipRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DualStage {
    Enable,
    WaitEnabled,
    DragBegin,
    DragMove,
    DragEnd,
    WaitDragged,
    DoubleTap,
    WaitSwapped,
    Press,
    WaitStart,
    Hold,
    WaitSaved,
    Disable,
    WaitDisabled,
    BackToPhoto,
}

impl DualCamPip {
    pub fn new() -> Self {
        Self {
            run: ClipRun::new("dual_cam_pip_record"),
            stage: DualStage::Enable,
            pacer: TouchPacer::default(),
            drag_index: 0,
            center_before: None,
            drag_origin: None,
            source_before: None,
            taps_sent: 0,
            clip: None,
        }
    }
}

impl SmokeStep for DualCamPip {
    fn name(&self) -> &'static str {
        "dual_cam_pip_record"
    }

    fn stage(&self) -> String {
        format!("{:?}", self.stage)
    }

    fn clips(&self) -> Vec<ClipRecord> {
        self.clip.iter().cloned().collect()
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        let ui = match need_ui(obs) {
            Ok(ui) => ui,
            Err(reason) => return Poll::Fail(reason),
        };
        match self.stage {
            DualStage::Enable => {
                cmds.actions.push(ScreenAction::DualCamToggled(DualCamToggle::On));
                self.stage = DualStage::WaitEnabled;
            }
            DualStage::WaitEnabled => {
                if ui.pip.enabled
                    && ui.live.dual_cam.enabled == DualCamToggle::On
                    && ui.pip.center_surface_fraction.is_some()
                    && obs.shows_live
                {
                    if ui.pill.effective_fps.as_u32() > DUAL_CAM_MAX_FPS {
                        return Poll::Fail(format!(
                            "в Dual-Cam плашка обещает {:?} к/с (> {DUAL_CAM_MAX_FPS})",
                            ui.pill.effective_fps
                        ));
                    }
                    self.stage = DualStage::DragBegin;
                }
            }
            DualStage::DragBegin => {
                if !self.pacer.ready(obs.now) {
                    return Poll::Wait;
                }
                let Some(center) = ui.pip.center_surface_fraction else {
                    return Poll::Fail("карточки PiP нет на экране при включённом Dual-Cam".to_owned());
                };
                self.center_before = Some((ui.pip.geometry.center_x.value(), ui.pip.geometry.center_y.value()));
                self.drag_origin = Some(center);
                cmds.touches.push((TouchPhase::Began, center));
                self.drag_index = 0;
                self.stage = DualStage::DragMove;
            }
            DualStage::DragMove => {
                if !self.pacer.ready(obs.now) {
                    return Poll::Wait;
                }
                let Some((origin_x, origin_y)) = self.drag_origin else {
                    return Poll::Fail("внутренняя ошибка: нет начала перетаскивания".to_owned());
                };
                self.drag_index += 1;
                let progress = f64::from(self.drag_index) / f64::from(PIP_DRAG_STEPS);
                cmds.touches.push((
                    TouchPhase::Moved,
                    (
                        origin_x + PIP_DRAG_DELTA.0 * progress,
                        origin_y + PIP_DRAG_DELTA.1 * progress,
                    ),
                ));
                if self.drag_index >= PIP_DRAG_STEPS {
                    self.stage = DualStage::DragEnd;
                }
            }
            DualStage::DragEnd => {
                if !self.pacer.ready(obs.now) {
                    return Poll::Wait;
                }
                let Some((origin_x, origin_y)) = self.drag_origin else {
                    return Poll::Fail("внутренняя ошибка: нет начала перетаскивания".to_owned());
                };
                cmds.touches.push((
                    TouchPhase::Ended,
                    (origin_x + PIP_DRAG_DELTA.0, origin_y + PIP_DRAG_DELTA.1),
                ));
                self.stage = DualStage::WaitDragged;
            }
            DualStage::WaitDragged => {
                let Some((before_x, before_y)) = self.center_before else {
                    return Poll::Fail("внутренняя ошибка: нет геометрии до перетаскивания".to_owned());
                };
                let moved_x = (ui.pip.geometry.center_x.value() - before_x).abs();
                let moved_y = (ui.pip.geometry.center_y.value() - before_y).abs();
                if moved_x >= PIP_MIN_MOVE_FRACTION || moved_y >= PIP_MIN_MOVE_FRACTION {
                    self.source_before = Some(ui.pip.geometry.window_source);
                    self.taps_sent = 0;
                    self.stage = DualStage::DoubleTap;
                }
            }
            DualStage::DoubleTap => {
                if !self.pacer.ready(obs.now) {
                    return Poll::Wait;
                }
                let Some(center) = ui.pip.center_surface_fraction else {
                    return Poll::Fail("карточка PiP исчезла после перетаскивания".to_owned());
                };
                // Два касания подряд: Began/Ended, Began/Ended — распознаются как двойной тап по карточке.
                let phase = if self.taps_sent.is_multiple_of(2) {
                    TouchPhase::Began
                } else {
                    TouchPhase::Ended
                };
                cmds.touches.push((phase, center));
                self.taps_sent += 1;
                if self.taps_sent >= 4 {
                    self.stage = DualStage::WaitSwapped;
                }
            }
            DualStage::WaitSwapped => {
                let Some(before) = self.source_before else {
                    return Poll::Fail("внутренняя ошибка: нет источника окошка до обмена".to_owned());
                };
                if ui.pip.geometry.window_source != before {
                    self.stage = DualStage::Press;
                }
            }
            DualStage::Press => match self.run.press_when_armed(obs, cmds, Some(DUAL_CAM_MAX_FPS)) {
                Ok(true) => self.stage = DualStage::WaitStart,
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            DualStage::WaitStart => match self.run.recording_started(obs) {
                Ok(true) => self.stage = DualStage::Hold,
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            DualStage::Hold => {
                if held(&self.run, obs.now, SHORT_CLIP_HOLD) {
                    self.run.press_stop(obs, cmds);
                    self.stage = DualStage::WaitSaved;
                }
            }
            DualStage::WaitSaved => {
                if let Some(clip) = self.run.saved_clip(obs) {
                    self.clip = Some(clip);
                    self.stage = DualStage::Disable;
                }
            }
            DualStage::Disable => {
                cmds.actions.push(ScreenAction::DualCamToggled(DualCamToggle::Off));
                self.stage = DualStage::WaitDisabled;
            }
            DualStage::WaitDisabled => {
                if !ui.pip.enabled && ui.live.dual_cam.enabled == DualCamToggle::Off {
                    cmds.actions.push(ScreenAction::ModeSelected(CaptureMode::Photo));
                    self.stage = DualStage::BackToPhoto;
                }
            }
            DualStage::BackToPhoto => {
                if obs.screen.state.mode == ModeKind::Photo {
                    let uri = self.clip.as_ref().map_or("?", |clip| clip.uri.as_str());
                    return Poll::Done(format!(
                        "карточка перетащена, камеры обменяны ({:?}), файл {uri} записан, Dual-Cam выключен",
                        ui.pip.geometry.window_source
                    ));
                }
            }
        }
        Poll::Wait
    }
}
