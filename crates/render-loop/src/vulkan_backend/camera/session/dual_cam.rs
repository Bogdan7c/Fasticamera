//! Интеграция координатора `DualCamCoordinator` в `CameraSession` (сессия 09).
//!
//! Держит связку между вторым потоком камеры (`secondary_frames`), экранным проходом PiP и
//! однофайловой записью видеокодера, не раздувая `session.rs` и `video_probe.rs`.

use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::swapchain::{DisplayColorSpace, DisplayFrame};
use shell_contract::clock::MonotonicNanos;

use super::super::continuity::Screen;
use super::super::dual_cam::PreparedSecondary;
use super::super::pipelines::{CameraPipelines, StagedDisplayPip};
use super::{CameraSession, Prepared};
use crate::viewfinder::ViewfinderPainter;

impl CameraSession {
    /// Опрашивает поток второй камеры и импортирует новый кадр перед решением `judge_tick`.
    pub(super) fn prepare_dual_cam_tick(
        &mut self,
        serial: super::SubmissionSerial,
        color_space: DisplayColorSpace,
    ) -> PreparedSecondary {
        let gamut = isp_vulkan::viewfinder::gamut_for_display(color_space);
        let output_profile = self.video_probe.active_output_profile(gamut);
        let fallback_white = self.white.current_white();
        let all_gpu_idle = self.tracker.everything_completed();
        self.dual_cam
            .prepare_tick(serial, color_space, output_profile, fallback_white, all_gpu_idle)
    }

    /// Обновляет `DualCamCoordinator` после применения команды `SetDualCam` или смены Look/ToneBase.
    pub(super) fn sync_dual_cam_settings(&mut self) {
        let all_gpu_idle = self.tracker.everything_completed();
        self.dual_cam.sync_settings(
            self.settings.dual_cam,
            &self.settings.look,
            self.settings.tone_base,
            self.settings.lens_shading,
            all_gpu_idle,
        );
    }

    /// Перед записью основного контента прогоняет `SecondaryIspChain` (если есть новый кадр
    /// второй камеры) и ставит оверлей PiP на этот кадр экрана.
    pub(super) fn record_dual_cam_before_display(
        &mut self,
        pipelines: &mut CameraPipelines,
        frame: &DisplayFrame,
        prepared: &Prepared,
        prepared_secondary: &PreparedSecondary,
        now: MonotonicNanos,
    ) {
        if self.settings.painter == ViewfinderPainter::Isp
            && let PreparedSecondary::NewFrame(pending) = prepared_secondary
        {
            self.dual_cam
                .record_secondary_isp(frame.command_buffer(), frame.ring_slot(), pending);
        }

        if self.settings.painter != ViewfinderPainter::Isp || !self.dual_cam.is_enabled() {
            pipelines.stage_display_pip(None);
            return;
        }

        let prefer_held = prepared
            .transition
            .as_ref()
            .is_some_and(|transition| transition.plan.screen == Screen::Held);
        let in_primary_switch = prefer_held
            || prepared.stream_inactive
            || self.continuity.is_holding()
            || self.video_probe.is_stream_inactive();
        let blur_px = self.dual_cam.primary_display_blur_px(in_primary_switch, now.as_nanos());

        let staged = self
            .dual_cam
            .secondary_display_source()
            .map(|(secondary_image, secondary_window)| StagedDisplayPip {
                secondary_image,
                secondary_window,
                pip: self.dual_cam.config().pip,
                primary_blur_px: blur_px,
            });
        pipelines.stage_display_pip(staged);
    }

    /// Ориентация, с которой открыта основная видеоцепочка (для проекции PiP в буфер кодера).
    pub(super) fn primary_encoder_initial_orientation(&self, pipelines: &CameraPipelines) -> SensorOrientation {
        pipelines.video_chain_initial_orientation().unwrap_or_else(|| {
            self.active_stream_passport
                .as_ref()
                .map_or(SensorOrientation::Degrees90, |passport| passport.sensor_orientation)
        })
    }
}
