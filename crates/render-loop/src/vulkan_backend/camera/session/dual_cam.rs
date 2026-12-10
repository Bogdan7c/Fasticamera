//! Интеграция координатора `DualCamCoordinator` в `CameraSession` (сессия 09).
//!
//! Держит связку между вторым потоком камеры (`secondary_frames`), экранным проходом PiP и
//! однофайловой записью видеокодера, не раздувая `session.rs` и `video_path`.

use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::swapchain::{DisplayColorSpace, DisplayFrame};
use isp_vulkan::viewfinder::gamut_for_display;
use shell_contract::clock::MonotonicNanos;

use super::super::continuity::Screen;
use super::super::dual_cam::PreparedSecondary;
use super::super::dual_cam::pairing::RearPairing;
use super::super::pipelines::{CameraPipelines, StagedDisplayPip};
use super::super::video_path::step_ring::StepSlot;
use super::{CameraSession, Prepared};
use crate::viewfinder::{DualCamArm, DualCamRenderConfig, VideoArmSpec, ViewfinderPainter};

impl CameraSession {
    /// Опрашивает поток второй камеры и импортирует новый кадр перед решением `judge_tick`.
    pub(super) fn prepare_dual_cam_tick(
        &mut self,
        serial: super::SubmissionSerial,
        color_space: DisplayColorSpace,
    ) -> PreparedSecondary {
        // Взведённый видеопуть берёт кадр второй камеры на каждом шаге задней (`video_steps`): тик показа
        // её не опрашивает, а компонует уже готовый выход `SecondaryIspChain`.
        if self.video_path.is_armed() {
            return PreparedSecondary::ReuseCached;
        }
        let gamut = isp_vulkan::viewfinder::gamut_for_display(color_space);
        let output_profile = self.video_path.active_output_profile(gamut);
        let fallback_white = self.white.current_white();
        let all_gpu_idle = self.tracker.everything_completed();
        self.dual_cam
            .prepare_tick(serial, color_space, output_profile, fallback_white, all_gpu_idle)
    }

    /// Обновляет `DualCamCoordinator` после команды `SetDualCam`, взвода/снятия видеопути или смены Look/ToneBase.
    pub(super) fn sync_dual_cam_settings(&mut self) {
        let all_gpu_idle = self.tracker.everything_completed();
        let config = self.effective_dual_cam_config();
        self.dual_cam.sync_settings(
            config,
            &self.settings.look,
            self.settings.tone_base,
            self.settings.lens_shading,
            all_gpu_idle,
        );
    }

    /// Действующая конфигурация `Dual-Cam`.
    ///
    /// * **Включение и выключение — только спецификация взвода.** `DualCamArm::RearPlusFront` включает режим,
    ///   `DualCamArm::Off` и невзведённый путь его выключают, что бы ни прислала команда `SetDualCam`: второго
    ///   источника «вкл/выкл» нет (D1 §4, F1).
    /// * **Геометрия карточки и зеркало** — живой канал: перевзвод в записи запрещён, а перетаскивание и щипок
    ///   (`VD17`) идут и во время записи. Поэтому, пока `SetDualCam` приносит `enabled: true`, его геометрия и
    ///   зеркало побеждают значения из спецификации (те — лишь начальные). Живой канал сбрасывается при каждом
    ///   снятии взвода ([`Self::disarm_dual_cam_pairs`]), чтобы старая геометрия не пережила файл.
    fn effective_dual_cam_config(&self) -> DualCamRenderConfig {
        let live = self.settings.dual_cam;
        match self.armed_video_spec().map(|spec| spec.dual_cam) {
            Some(DualCamArm::RearPlusFront(_)) if live.enabled => live,
            Some(DualCamArm::RearPlusFront(initial)) => DualCamRenderConfig {
                enabled: true,
                ..initial
            },
            Some(DualCamArm::Off) | None => DualCamRenderConfig::default(),
        }
    }

    /// Взвод видеопути: кадры фронталки идут своими шагами по очереди без потерь, в пары по частоте файла.
    pub(super) fn arm_dual_cam_pairs(&mut self, spec: &VideoArmSpec) {
        self.dual_cam
            .activate_paired_fronts(spec.fps, spec.stabilization.look_ahead_frames());
        self.sync_dual_cam_settings();
    }

    /// Снятие взвода: фронталка возвращается к опросу тиком показа, живой канал геометрии сбрасывается (следующий
    /// взвод начнёт с геометрии своей спецификации, а не с карточки, оставленной предыдущим файлом), режим
    /// `Dual-Cam` выключается — включает его только взвод.
    pub(super) fn disarm_dual_cam_pairs(&mut self) {
        self.dual_cam.deactivate_paired_fronts();
        self.settings.dual_cam = DualCamRenderConfig::default();
        self.sync_dual_cam_settings();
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
            || self.video_path.is_stream_inactive();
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

    /// Вторая камера (`Dual-Cam`): при парах выход задней берёт кадр фронталки из кольца (фронталка идёт своими
    /// шагами); без пар — прежний путь (выключенный режим возвращает кадры второй камеры).
    pub(super) fn record_step_secondary(
        &mut self,
        serial: super::SubmissionSerial,
        command_buffer: ash::vk::CommandBuffer,
        slot: StepSlot,
        rear_ts_ns: i64,
    ) -> (PreparedSecondary, Option<RearPairing>) {
        if self.dual_cam.paired_fronts_active() {
            return (PreparedSecondary::Inactive, self.dual_cam.pair_rear_output(rear_ts_ns));
        }
        let (color_space, _) = self.step_display;
        let gamut = gamut_for_display(color_space);
        let output_profile = self.video_path.active_output_profile(gamut);
        let fallback_white = self.white.current_white();
        let all_gpu_idle = self.tracker.everything_completed();
        let prepared = self
            .dual_cam
            .prepare_tick(serial, color_space, output_profile, fallback_white, all_gpu_idle);
        if let PreparedSecondary::NewFrame(pending) = &prepared {
            self.dual_cam
                .record_secondary_isp(command_buffer, slot.resource_slot, pending);
        }
        (prepared, None)
    }
}
