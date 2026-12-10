//! Тексты «чего ещё не хватает» для стадий ожидания сценария `video`.
//!
//! Таймаут шага на телефоне печатает только `stage()` последней стадии. Раньше там стояло голое имя стадии
//! («WaitStillAndZoom»), и по логу нельзя было понять, чего именно не дождались: фото, зума или обоих. Здесь —
//! чистые функции над наблюдением тика (как и вердикты в `video_ui_smoke_steps`): каждая возвращает список
//! несошедшихся условий, а юнит-тесты проверяют тексты без телефона.

use render_loop::viewfinder::VideoProbeCommandOutcome;

use super::video_ui_smoke_obs::TickObs;
use crate::camera_screen_source::{ShutterActivity, ZoomView};

/// Склеивает несошедшиеся условия в одну строку стадии; пусто — условий не осталось.
fn join_missing(missing: Vec<String>) -> Option<String> {
    if missing.is_empty() {
        None
    } else {
        Some(missing.join("; "))
    }
}

/// Строка стадии для причины таймаута: имя стадии и, если есть, чего ей ещё не хватает.
pub fn stage_line(stage: impl std::fmt::Debug, missing: Option<&str>) -> String {
    match missing {
        Some(missing) => format!("{stage:?}: {missing}"),
        None => format!("{stage:?}"),
    }
}

/// Что рендер ответил на последнюю команду видеофото. Различает три случая, которые на телефоне выглядят молча
/// одинаково: команда рендеру не доходила, рендер её отклонил (с причиной), рендер принял задание, но итога нет.
pub fn still_command_note(outcome: Option<&VideoProbeCommandOutcome>) -> String {
    match outcome {
        None => "команда видеофото рендеру не доходила".to_owned(),
        Some(VideoProbeCommandOutcome::Applied) => {
            "рендер принял задание видеофото, итога (кадр или отказ) ещё нет".to_owned()
        }
        Some(VideoProbeCommandOutcome::Rejected { reason }) => format!("рендер отклонил видеофото: {reason}"),
        Some(other) => format!("исход команды видеофото в рендере: {other:?}"),
    }
}

/// Что наблюдали на момент нажатия фото и зума (для сверки на каждом тике).
#[derive(Debug, Clone, Copy)]
pub struct StillZoomExpectation {
    pub stills_before: usize,
    pub zoom_before_milli: u32,
    pub zoom_target_milli: u32,
}

/// Чего не хватает стадии «фото из записи + зум»; `None` — всё сошлось.
pub fn still_and_zoom_missing(
    expectation: StillZoomExpectation,
    stills_now: usize,
    zoom: ZoomView,
    zoom_reached: bool,
    still_outcome: Option<&VideoProbeCommandOutcome>,
) -> Option<String> {
    let mut missing = Vec::new();
    if stills_now <= expectation.stills_before {
        missing.push(format!(
            "фото нет (было {}, сейчас {}; {})",
            expectation.stills_before,
            stills_now,
            still_command_note(still_outcome)
        ));
    }
    if !zoom_reached {
        missing.push(format!(
            "зум {}→{}‰ не достигнут (сейчас {}‰{})",
            expectation.zoom_before_milli,
            expectation.zoom_target_milli,
            zoom.ratio_milli,
            if zoom.gliding {
                ", плавный переход идёт"
            } else {
                ""
            }
        ));
    }
    join_missing(missing)
}

/// Чего не хватает до «запись идёт»: затвор, рекордер и видеопуть должны согласиться.
pub fn recording_start_missing(obs: &TickObs) -> Option<String> {
    let mut missing = Vec::new();
    let state = &obs.screen.state;
    if state.shutter_activity != ShutterActivity::Recording {
        missing.push(format!("затвор {:?}, ждём Recording", state.shutter_activity));
    }
    if !state.video_recorder_recording {
        missing.push("рекордер ещё не пишет".to_owned());
    }
    match obs.probe.as_ref() {
        None => missing.push("наблюдения видеопути нет".to_owned()),
        Some(probe) => {
            if probe.phase != render_loop::viewfinder::VideoPathPhase::Recording {
                missing.push(format!("фаза пути {:?}, ждём Recording", probe.phase));
            }
            if !probe.encoder_attached {
                missing.push("кодер не подключён".to_owned());
            }
        }
    }
    join_missing(missing)
}

/// Чего не хватает до паузы (`want_paused`) или до возобновления (`!want_paused`).
pub fn pause_state_missing(obs: &TickObs, want_paused: bool) -> Option<String> {
    let (wanted_activity, wanted_name) = if want_paused {
        (ShutterActivity::Paused, "Paused")
    } else {
        (ShutterActivity::Recording, "Recording")
    };
    let mut missing = Vec::new();
    let activity = obs.screen.state.shutter_activity;
    if activity != wanted_activity {
        missing.push(format!("затвор {activity:?}, ждём {wanted_name}"));
    }
    match obs.probe.as_ref() {
        None => missing.push("наблюдения видеопути нет".to_owned()),
        Some(probe) if probe.paused != want_paused => {
            missing.push(format!("в рендере paused={}, ждём {want_paused}", probe.paused));
        }
        Some(_) => {}
    }
    join_missing(missing)
}

/// Чего не хватает до «ролик сохранён»: затвор в покое, путь снова взведён, в журнале новый ролик.
pub fn saved_clip_missing(obs: &TickObs, clips_before: usize) -> Option<String> {
    let mut missing = Vec::new();
    let activity = obs.screen.state.shutter_activity;
    if activity != ShutterActivity::Idle {
        missing.push(format!("затвор {activity:?}, ждём Idle"));
    }
    match obs.probe.as_ref() {
        None => missing.push("наблюдения видеопути нет".to_owned()),
        Some(probe) => {
            if probe.phase != render_loop::viewfinder::VideoPathPhase::Armed || probe.encoder_attached {
                missing.push(format!(
                    "путь {:?}, кодер подключён={}, ждём Armed без кодера",
                    probe.phase, probe.encoder_attached
                ));
            }
        }
    }
    if obs.clip_uris.len() <= clips_before {
        missing.push(format!("нового ролика в журнале нет (было {clips_before})"));
    }
    join_missing(missing)
}

#[cfg(test)]
mod tests {
    use camera_contract::ids::LensFacing;

    use super::*;

    fn zoom(ratio_milli: u32, gliding: bool) -> ZoomView {
        ZoomView {
            ratio_milli,
            facing: LensFacing::Back,
            wheel_open: false,
            gliding,
        }
    }

    const EXPECTATION: StillZoomExpectation = StillZoomExpectation {
        stills_before: 0,
        zoom_before_milli: 1000,
        zoom_target_milli: 2000,
    };

    /// Ровно тот случай телефона 09.12: фото нет, зум стоит. Текст называет ОБА недостающих условия и то, что
    /// рендер ответил на команду фото.
    #[test]
    fn missing_still_and_zoom_are_both_named_with_the_render_answer() {
        let text = still_and_zoom_missing(
            EXPECTATION,
            0,
            zoom(1000, false),
            false,
            Some(&VideoProbeCommandOutcome::Applied),
        )
        .expect("условия не сошлись");
        assert_eq!(
            text,
            "фото нет (было 0, сейчас 0; рендер принял задание видеофото, итога (кадр или отказ) ещё нет); \
             зум 1000→2000‰ не достигнут (сейчас 1000‰)"
        );
    }

    #[test]
    fn a_saved_still_leaves_only_the_zoom_in_the_text() {
        let text = still_and_zoom_missing(EXPECTATION, 1, zoom(1400, true), false, None).expect("зум не дошёл");
        assert_eq!(text, "зум 1000→2000‰ не достигнут (сейчас 1400‰, плавный переход идёт)");
    }

    #[test]
    fn a_render_refusal_is_quoted_with_its_reason() {
        let text = still_and_zoom_missing(
            EXPECTATION,
            0,
            zoom(2000, false),
            true,
            Some(&VideoProbeCommandOutcome::Rejected {
                reason: "живой видеокадр ISP ещё не готов".to_owned(),
            }),
        )
        .expect("фото нет");
        assert_eq!(
            text,
            "фото нет (было 0, сейчас 0; рендер отклонил видеофото: живой видеокадр ISP ещё не готов)"
        );
    }

    /// Строка, которую увидит владелец в причине таймаута шага: имя стадии и недостающее, как в задании.
    #[test]
    fn the_stage_line_names_the_stage_and_what_is_still_missing() {
        #[derive(Debug)]
        enum Stage {
            WaitStillAndZoom,
        }
        let missing = still_and_zoom_missing(EXPECTATION, 0, zoom(1000, false), false, None);
        assert_eq!(
            stage_line(Stage::WaitStillAndZoom, missing.as_deref()),
            "WaitStillAndZoom: фото нет (было 0, сейчас 0; команда видеофото рендеру не доходила); \
             зум 1000→2000‰ не достигнут (сейчас 1000‰)"
        );
        assert_eq!(stage_line(Stage::WaitStillAndZoom, None), "WaitStillAndZoom");
    }

    #[test]
    fn nothing_is_missing_when_both_conditions_hold() {
        assert_eq!(
            still_and_zoom_missing(EXPECTATION, 1, zoom(2000, false), true, None),
            None
        );
    }

    #[test]
    fn a_command_that_never_reached_the_render_is_told_apart_from_an_accepted_one() {
        assert_eq!(still_command_note(None), "команда видеофото рендеру не доходила");
        assert_ne!(
            still_command_note(None),
            still_command_note(Some(&VideoProbeCommandOutcome::Applied))
        );
    }
}
