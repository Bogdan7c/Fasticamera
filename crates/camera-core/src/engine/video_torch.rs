//! Управление фонариком при видеозаписи (`Torch Off / On / Auto`, решение A3).
//!
//! Инварианты владельца (A3):
//! * `Off` — светодиод выключен всегда.
//! * `On` — постоянный `FlashControl::Torch`, если у активной камеры есть вспышка.
//! * `Auto` — во время простого предпросмотра не горит; на переходе к активной видеозаписи
//!   (`VideoRecordingActivity::Active`) ОДИН РАЗ проверяет сцену AE против порога
//!   `auto_fire_min_mid_gray_log2_seconds_iso` (`5.5`) и, если темно, защёлкивает
//!   [`VideoTorchState::OnAutoLatched`] на весь ролик (без мигания в середине съёмки). По
//!   окончании записи (`Inactive`) авто-фонарик гасится.

use camera_contract::flash::{
    FlashControl, FlashUnit, VideoRecordingActivity, VideoTorchMode, VideoTorchState, VideoTorchStatus,
};

use crate::three_a_control::{PlanRefresh, SceneForFlash};

/// Контроллер постоянного света при видеозаписи.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::engine) struct VideoTorchController {
    mode: VideoTorchMode,
    recording: VideoRecordingActivity,
    state: VideoTorchState,
}

impl VideoTorchController {
    /// Меняет пользовательский выбор режима (`Off` / `On` / `Auto`).
    pub(in crate::engine) fn set_mode(
        &mut self,
        mode: VideoTorchMode,
        scene: SceneForFlash,
        flash_unit: FlashUnit,
        auto_fire_threshold_log2: f64,
    ) -> PlanRefresh {
        let prev = self.status();
        self.mode = mode;
        self.state = match (mode, flash_unit.is_present()) {
            (_, false) | (VideoTorchMode::Off, true) => VideoTorchState::Off,
            (VideoTorchMode::On, true) => VideoTorchState::OnManual,
            (VideoTorchMode::Auto, true) => match self.recording {
                VideoRecordingActivity::Inactive => VideoTorchState::Off,
                VideoRecordingActivity::Active => {
                    let already_latched =
                        prev.mode == VideoTorchMode::Auto && prev.state == VideoTorchState::OnAutoLatched;
                    if already_latched || is_scene_dark(scene, auto_fire_threshold_log2) {
                        VideoTorchState::OnAutoLatched
                    } else {
                        VideoTorchState::Off
                    }
                }
            },
        };
        if self.status() != prev {
            PlanRefresh::Changed
        } else {
            PlanRefresh::Unchanged
        }
    }

    /// Фиксирует старт/остановку активной видеозаписи (`A3`: защёлка `Auto` только в момент старта).
    pub(in crate::engine) fn set_recording_activity(
        &mut self,
        activity: VideoRecordingActivity,
        scene: SceneForFlash,
        flash_unit: FlashUnit,
        auto_fire_threshold_log2: f64,
    ) -> PlanRefresh {
        let prev = (self.recording, self.state);
        let transitioned_to_active =
            self.recording == VideoRecordingActivity::Inactive && activity == VideoRecordingActivity::Active;
        self.recording = activity;
        self.state = match (self.mode, flash_unit.is_present()) {
            (_, false) | (VideoTorchMode::Off, true) => VideoTorchState::Off,
            (VideoTorchMode::On, true) => VideoTorchState::OnManual,
            (VideoTorchMode::Auto, true) => match activity {
                VideoRecordingActivity::Inactive => VideoTorchState::Off,
                VideoRecordingActivity::Active => {
                    if transitioned_to_active {
                        if is_scene_dark(scene, auto_fire_threshold_log2) {
                            VideoTorchState::OnAutoLatched
                        } else {
                            VideoTorchState::Off
                        }
                    } else {
                        self.state
                    }
                }
            },
        };
        if (self.recording, self.state) != prev {
            PlanRefresh::Changed
        } else {
            PlanRefresh::Unchanged
        }
    }

    /// Значение `android.flash.mode` для повторяющегося запроса вне разовой вспышки.
    pub(in crate::engine) const fn control_for_repeating(self) -> FlashControl {
        if self.state.is_lit() {
            FlashControl::Torch
        } else {
            FlashControl::Off
        }
    }

    pub(in crate::engine) const fn status(self) -> VideoTorchStatus {
        VideoTorchStatus {
            mode: self.mode,
            state: self.state,
        }
    }
}

fn is_scene_dark(scene: SceneForFlash, threshold_log2: f64) -> bool {
    let SceneForFlash::Measured { mid_gray_product } = scene else {
        return false;
    };
    mid_gray_product.seconds_iso().log2() >= threshold_log2
}

#[cfg(test)]
mod tests {
    use camera_contract::auto_exposure::ExposureProduct;

    use super::*;

    fn measured(log2_seconds_iso: f64) -> SceneForFlash {
        SceneForFlash::Measured {
            mid_gray_product: ExposureProduct::from_seconds_iso(log2_seconds_iso.exp2()).unwrap(),
        }
    }

    #[test]
    fn off_on_and_auto_latch_once_at_recording_start() {
        let mut ctrl = VideoTorchController::default();
        assert_eq!(ctrl.control_for_repeating(), FlashControl::Off);

        // В ручном On фонарик горит сразу и на превью, и на записи (если вспышка есть).
        assert_eq!(
            ctrl.set_mode(VideoTorchMode::On, measured(2.0), FlashUnit::Present, 5.5),
            PlanRefresh::Changed
        );
        assert_eq!(ctrl.status().state, VideoTorchState::OnManual);
        assert_eq!(ctrl.control_for_repeating(), FlashControl::Torch);

        // Вся цепочка состояния проверена.
        assert_eq!(ctrl.control_for_repeating(), FlashControl::Torch);

        // В Auto на превью (до Active) в темноте фонарик выключен.
        let mut auto_ctrl = VideoTorchController::default();
        auto_ctrl.set_mode(VideoTorchMode::Auto, measured(7.0), FlashUnit::Present, 5.5);
        assert_eq!(auto_ctrl.control_for_repeating(), FlashControl::Off);

        // На яркой сцене при старте записи не зажигается.
        auto_ctrl.set_recording_activity(VideoRecordingActivity::Active, measured(3.0), FlashUnit::Present, 5.5);
        assert_eq!(auto_ctrl.status().state, VideoTorchState::Off);
        auto_ctrl.set_recording_activity(VideoRecordingActivity::Inactive, measured(3.0), FlashUnit::Present, 5.5);

        // В темноте при старте записи защёлкивается на весь ролик и НЕ тухнет даже если стало светло.
        assert_eq!(
            auto_ctrl.set_recording_activity(VideoRecordingActivity::Active, measured(6.5), FlashUnit::Present, 5.5),
            PlanRefresh::Changed
        );
        assert_eq!(auto_ctrl.status().state, VideoTorchState::OnAutoLatched);
        assert_eq!(
            auto_ctrl.set_recording_activity(VideoRecordingActivity::Active, measured(1.0), FlashUnit::Present, 5.5),
            PlanRefresh::Unchanged
        );
        assert_eq!(auto_ctrl.control_for_repeating(), FlashControl::Torch);

        // Остановка записи снимает защёлку.
        assert_eq!(
            auto_ctrl.set_recording_activity(VideoRecordingActivity::Inactive, measured(1.0), FlashUnit::Present, 5.5),
            PlanRefresh::Changed
        );
        assert_eq!(auto_ctrl.status().state, VideoTorchState::Off);
        assert_eq!(auto_ctrl.control_for_repeating(), FlashControl::Off);
    }
}
