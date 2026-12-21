//! Действия человека над экспозицией, фокусом и белым и отказы команд — основа журнала (`BaseRecord`, без слоя).
//!
//! Правила:
//! * пишется ФАКТ, а не нажатие (E24, E43): запись даёт только команда, которую движок принял (`Accepted`). Та же
//!   команда с тем же значением (`AlreadyInState`) и отклонённая (`Unsupported`, `InvalidState`) действием не
//!   становится — отказ белого оформлен событием `white_take_refused`;
//! * значение берётся из состояния ПОСЛЕ решения, а не из команды: белое прижато к пределам конфига, ручные значения
//!   читаются из принятого намерения;
//! * основа пишется при включённом общем тумблере независимо от слоёв (E12); журнал только наблюдает (E10): ни одна
//!   ветка движка не зависит от того, включена ли запись;
//! * каждая из команд движка размечена: вход человека, следствие настроек или жизненный цикл (sim-05, E133). Действие
//!   человека несёт кадр, обработанный движком последним (E135, `input_actions`).

use camera_contract::control::{Control, ExposureTime, FocusDistance, Iso};
use camera_contract::flash::VideoTorchMode;
use camera_contract::geometry::PixelSize;
use camera_contract::three_a::{AeAfLock, MeteringRegion, PointOfInterest};
use camera_contract::white::WhiteAdjustment;
use frame_journal::record::{
    ActionRecord, EventRecord, FollowPause, ManualValue, NormalizedRect, StaticLabel, TorchModeRecord, WhiteAxis,
    WhiteResumeRuleRecord,
};

use super::translate;
use crate::command::{CameraCommand, CommandOutcome};
use crate::engine::CameraEngine;
use crate::three_a_control::ThreeAIntent;
use crate::white::{WhiteFollowPause, WhiteResumeRule};

impl CameraEngine {
    /// Команда решена: записать действие человека (если движок её принял) или отказ взять белое.
    ///
    /// `intent_before` — намерение 3A до решения: по нему видно, поменяла ли команда компенсацию EV.
    pub(in crate::engine) fn journal_command_outcome(
        &self,
        command: &CameraCommand,
        outcome: &CommandOutcome,
        intent_before: &ThreeAIntent,
    ) {
        if !self.journal.is_base_active() {
            return;
        }
        match outcome {
            CommandOutcome::Accepted => self.journal_accepted_command(command, intent_before),
            CommandOutcome::InvalidState(reason) => {
                if matches!(command, CameraCommand::TakeWhite { .. }) {
                    self.journal.emit_event(EventRecord::WhiteTakeRefused {
                        reason: translate::command_refusal(*reason),
                    });
                }
            }
            CommandOutcome::AlreadyInState | CommandOutcome::Unsupported(_) => {}
        }
    }

    /// Принятая команда → записи основы. Разметка исчерпывающая (E133): новая команда не соберётся, пока ей не назовут
    /// класс. Класс определяет отправитель команды, а не её название (E43: вход пишет тот, кто его принял):
    ///
    /// * **человек** — команды, которые шлёт экран камеры от жеста или управление видео от пальца. Пишутся действием
    ///   вместе с кадром, который движок обработал последним (E135), и входят в повтор состояния нового файла (E136);
    /// * **следствие настроек** — команды приёмников настроек (`SettingsRuntime` → `EngineSettingsPort`). Входом порта
    ///   служит снимок и изменения настроек, а не команда: действие входом не записывается (пишется только
    ///   наблюдение, если оно уже было у этой команды, но не как вход);
    /// * **жизненный цикл и внутреннее** — открытие, поток, фон, запись видео, сценарии стенда. Порт породит их сам из
    ///   входов, поэтому записи-входа нет.
    fn journal_accepted_command(&self, command: &CameraCommand, before: &ThreeAIntent) {
        let intent = &self.desired.three_a;
        match command {
            // ---- Человек. Отправитель: экран камеры (`camera_screen_camera_port`), эффект жеста ----
            CameraCommand::FocusAndExposeAt { .. } => self.journal_metering_point(AeAfLock::Unlocked),
            CameraCommand::LockFocusAndExposureAt { .. } => self.journal_metering_point(AeAfLock::Locked),
            CameraCommand::ResetPointOfInterest => self.journal_human_action(ActionRecord::MeteringPointReset),
            CameraCommand::SetExposureBias { bias } => {
                self.journal_human_action(ActionRecord::ExposureBias { ev: bias.ev() });
            }
            // Отправитель в приложении — сценарии стенда (`scenario/camera/three_a*`): живой экран ручные значения
            // шлёт через `AdjustExposure`. Команда человеческая по смыслу (ручные значения), поэтому класс — человек.
            CameraCommand::ApplyControls { .. } => {
                // Команда несёт весь набор ручных значений: фокус входит в запись, компенсацию пишем отдельно, если
                // она сменилась вместе с набором.
                self.journal_human_action(ActionRecord::ManualExposure {
                    iso: manual_iso(intent.controls.iso),
                    shutter_ns: manual_shutter(intent.controls.shutter),
                    focus: Some(manual_focus(intent.controls.focus)),
                });
                if intent.controls.exposure_bias != before.controls.exposure_bias {
                    self.journal_human_action(ActionRecord::ExposureBias {
                        ev: intent.controls.exposure_bias.ev(),
                    });
                }
            }
            CameraCommand::AdjustExposure { .. } => {
                // Точечная правка выдержки или ISO фокус не трогает.
                self.journal_human_action(ActionRecord::ManualExposure {
                    iso: manual_iso(intent.controls.iso),
                    shutter_ns: manual_shutter(intent.controls.shutter),
                    focus: None,
                });
            }
            CameraCommand::SetWhite { transition, .. } => {
                let setting = self.white.held().setting;
                self.journal_human_action(ActionRecord::WhiteManual {
                    kelvin: setting.temperature.kelvin(),
                    duv: setting.tint.duv(),
                    transition: translate::transition(*transition),
                });
            }
            CameraCommand::AdjustWhite { adjustment, transition } => {
                let setting = self.white.held().setting;
                let (axis, value) = match adjustment {
                    WhiteAdjustment::Temperature(_) => (WhiteAxis::Temperature, setting.temperature.kelvin()),
                    WhiteAdjustment::Tint(_) => (WhiteAxis::Tint, setting.tint.duv()),
                };
                self.journal_human_action(ActionRecord::WhiteAdjust {
                    axis,
                    value,
                    transition: translate::transition(*transition),
                });
            }
            CameraCommand::TakeWhite { source, transition } => {
                self.journal_human_action(ActionRecord::WhiteTake {
                    source: StaticLabel::new(source.name()),
                    transition: translate::transition(*transition),
                });
            }
            CameraCommand::FollowWhite { source } => {
                self.journal_human_action(ActionRecord::WhiteFollow {
                    source: StaticLabel::new(source.name()),
                });
            }
            CameraCommand::SetWhiteFollowPause { pause } => {
                self.journal_human_action(ActionRecord::WhiteFollowPause {
                    pause: match pause {
                        WhiteFollowPause::Running => FollowPause::Running,
                        WhiteFollowPause::Paused => FollowPause::Paused,
                    },
                });
            }
            // Экран ставит паузу, пока открыт раздел калибровки, и снимает при закрытии: эффект жеста человека.
            // Пауза замораживает решения автоэкспозиции, поэтому порту она нужна как вход.
            CameraCommand::SetExposurePause { pause } => {
                self.journal_human_action(ActionRecord::ExposureTrackingPause {
                    pause: translate::exposure_pause(*pause),
                });
            }
            // Отправитель: управление видео (`video_control::driver`, палец на кнопке фонарика). Фонарик меняет свет
            // сцены: выбор режима — действие человека. `Accepted` приходит только при реальной смене состояния,
            // повтор того же режима записи не даёт.
            CameraCommand::SetVideoTorchMode { mode } => {
                self.journal_human_action(ActionRecord::Torch {
                    mode: match mode {
                        VideoTorchMode::Off => TorchModeRecord::Off,
                        VideoTorchMode::On => TorchModeRecord::On,
                        VideoTorchMode::Auto => TorchModeRecord::Auto,
                    },
                });
            }

            // ---- Следствие настроек. Отправитель: `SettingsRuntime` через `EngineSettingsPort` ----
            // Вход порта — `settings_change`/`settings_state`. Наблюдение «что принял движок» пишется как раньше, но
            // не как вход, и без кадра.
            CameraCommand::SetFlickerProtection { setting } => {
                self.journal.emit_action(ActionRecord::FlickerProtection {
                    mode: translate::flicker_mode(*setting),
                });
            }
            CameraCommand::SetWhiteResumeRule { rule } => {
                self.journal.emit_action(ActionRecord::WhiteResumeRule {
                    rule: match rule {
                        WhiteResumeRule::TakeFromSource => WhiteResumeRuleRecord::TakeFromSource,
                        WhiteResumeRule::KeepLast => WhiteResumeRuleRecord::KeepLast,
                    },
                });
            }
            // Отправитель один — настройки (`SettingsRuntime`); в `frame-journal` действие `white_follow_speed` не вход
            // (как `white_resume_rule`). Наблюдение пишется без кадра, как раньше.
            CameraCommand::SetWhiteFollowSpeed { speed } => {
                self.journal.emit_action(ActionRecord::WhiteFollowSpeed {
                    speed_ms: u32::try_from(speed.millis()).unwrap_or(u32::MAX),
                });
            }
            // «Тёплая пауза» потока: ставит приёмник настроек, пока открыта страница настроек.
            CameraCommand::SetStreamingPause { .. }
            | CameraCommand::SetLowLightPriority { .. }
            | CameraCommand::SetPhotoAutoMaxShutter { .. }
            | CameraCommand::SetVideoAutoLowLightFps { .. }
            | CameraCommand::SetVideoMotionShutterCap { .. } => {}

            // ---- Жизненный цикл и внутреннее приложения ----
            // Не действие человека над картинкой, но причина паузы в кадрах: без записи она в журнале необъяснима.
            CameraCommand::RestartStream => self.journal.emit_action(ActionRecord::CameraStreamRestart),
            // Открытие, режим, старт и стоп потока: сценарии и автозапуск видоискателя; режим видео — арминг записи.
            CameraCommand::Open { .. }
            | CameraCommand::Configure { .. }
            | CameraCommand::StartStreaming { .. }
            | CameraCommand::StopStreaming
            | CameraCommand::Close => {}
            // Фон и передний план: жизненный цикл приложения (`camera_service`).
            CameraCommand::EnterBackground | CameraCommand::EnterForeground => {}
            // Запись видео: арминг и конец записи (`video_recording`) — следствие `record_start`/`record_stop`.
            CameraCommand::SetThreeAProfile { .. }
            | CameraCommand::SetOpticalStabilization { .. }
            | CameraCommand::SetDualCam { .. }
            | CameraCommand::SetVideoRecordingActivity { .. }
            | CameraCommand::SetVideoLensLock { .. }
            | CameraCommand::SetStandbyPolicy { .. } => {}
            // Смену объектива человек просит каналом намерений (`lens_intent`); у самой команды отправителей в
            // приложении нет, только тесты и сценарии.
            CameraCommand::SwitchTo { .. } => {}
            // Брекетинг шлют только лабораторные сценарии (`three_a_steps_bracket`); снимок со вспышкой — решение
            // приложения о маршруте снимка (`still_capture_service`), вход человека там — нажатие затвора.
            CameraCommand::CaptureBracket { .. } | CameraCommand::CaptureFlashStill { .. } => {}
        }
    }

    /// Действие человека: пишется вместе с кадром, который движок обработал последним (E135).
    fn journal_human_action(&self, action: ActionRecord) {
        self.journal.emit_input_action(action, self.input_frame_anchor());
    }

    /// Тап принят: точка уже стоит в намерении, номер тапа — номер команды.
    fn journal_metering_point(&self, lock: AeAfLock) {
        if let Some(action) = self.metering_point_record(lock) {
            self.journal_human_action(action);
        }
    }

    /// Точка замера в силе как запись; `None` — точки нет. Общая для самого тапа и для повтора в начале файла.
    pub(super) fn metering_point_record(&self, lock: AeAfLock) -> Option<ActionRecord> {
        let PointOfInterest::Point { region, request } = self.desired.three_a.point else {
            return None;
        };
        let frame_size = self
            .session
            .as_ref()
            .map(|session| session.configured.stream.buffer_size);
        Some(ActionRecord::MeteringPoint {
            request: request.0,
            rect: region_rect(region, frame_size),
            lock: translate::lock_state(lock),
        })
    }
}

/// ISO человека или «авто».
pub(super) fn manual_iso(control: Control<Iso>) -> ManualValue<u32> {
    match control {
        Control::Auto => ManualValue::Auto,
        Control::Manual(iso) => ManualValue::Manual(iso.value()),
    }
}

/// Выдержка человека (нс) или «авто».
pub(super) fn manual_shutter(control: Control<ExposureTime>) -> ManualValue<i64> {
    match control {
        Control::Auto => ManualValue::Auto,
        Control::Manual(shutter) => {
            ManualValue::Manual(i64::try_from(shutter.duration().as_nanos()).unwrap_or(i64::MAX))
        }
    }
}

/// Ручная дистанция фокуса (диоптрии) или «авто».
pub(super) fn manual_focus(control: Control<FocusDistance>) -> ManualValue<f32> {
    match control {
        Control::Auto => ManualValue::Auto,
        Control::Manual(distance) => ManualValue::Manual(distance.diopters()),
    }
}

/// Область точки `[x, y, ширина, высота]` в долях кадра, обрезанная по границе (как её режет бэкенд: центр тапа
/// остаётся центром, сторона квадрата — доля МЕНЬШЕЙ стороны кадра). Размер кадра неизвестен — считаем кадр квадратным.
fn region_rect(region: MeteringRegion, frame: Option<PixelSize>) -> NormalizedRect {
    let (width, height) = frame.map_or((1.0_f32, 1.0_f32), |size| (size.width as f32, size.height as f32));
    let shorter = width.min(height).max(1.0);
    let half_width = region.size_fraction() * shorter / width.max(1.0) / 2.0;
    let half_height = region.size_fraction() * shorter / height.max(1.0) / 2.0;
    let (center_x, center_y) = (region.center().x(), region.center().y());
    let left = (center_x - half_width).max(0.0);
    let top = (center_y - half_height).max(0.0);
    let right = (center_x + half_width).min(1.0);
    let bottom = (center_y + half_height).min(1.0);
    [left, top, right - left, bottom - top]
}

#[cfg(test)]
mod tests {
    use camera_contract::three_a::SensorPoint;

    use super::*;

    fn region(x: f32, y: f32, fraction: f32) -> MeteringRegion {
        MeteringRegion::new(SensorPoint::new(x, y).expect("точка"), fraction).expect("регион")
    }

    #[test]
    fn the_region_keeps_the_tap_as_its_center_and_is_square_in_pixels() {
        let frame = PixelSize {
            width: 4000,
            height: 3000,
        };
        let [left, top, width, height] = region_rect(region(0.5, 0.5, 0.3), Some(frame));

        assert!((left + width / 2.0 - 0.5).abs() < 1e-6 && (top + height / 2.0 - 0.5).abs() < 1e-6);
        // Сторона — доля меньшей стороны кадра: 0,3 × 3000 = 900 пикселей и по ширине, и по высоте.
        assert!(
            (width * 4000.0 - 900.0).abs() < 0.5,
            "ширина в пикселях: {}",
            width * 4000.0
        );
        assert!(
            (height * 3000.0 - 900.0).abs() < 0.5,
            "высота в пикселях: {}",
            height * 3000.0
        );
    }

    #[test]
    fn a_tap_at_the_edge_is_clipped_to_the_frame_and_not_shifted() {
        let [left, top, width, height] = region_rect(region(0.0, 1.0, 0.4), None);

        assert_eq!((left, top), (0.0, 0.8), "края кадра — граница области");
        assert!(
            (width - 0.2).abs() < 1e-6 && (height - 0.2).abs() < 1e-6,
            "обрезана половина: {width} × {height}"
        );
    }

    #[test]
    fn manual_values_keep_zero_distinct_from_auto() {
        assert_eq!(manual_iso(Control::Auto), ManualValue::Auto);
        assert_eq!(
            manual_iso(Control::Manual(Iso::new(100).expect("ISO"))),
            ManualValue::Manual(100)
        );
        assert_eq!(
            manual_focus(Control::Manual(FocusDistance::INFINITY)),
            ManualValue::Manual(0.0)
        );
        assert_eq!(manual_focus(Control::Auto), ManualValue::Auto);
    }
}
