//! Подготовка нового кадра второй камеры к проходу `SecondaryIspChain`: параметры ISP, белая, цепочка под поток,
//! импорт `AHardwareBuffer` и acquire-fence. Общая для тика показа (невзведённый путь) и шага фронталки
//! взведённого видеопути. Любой отказ возвращает лизинг камере и считается в `secondary_frame_failures`.

use gpu_vulkan::hardware_buffer_cache::SubmissionSerial;
use gpu_vulkan::swapchain::DisplayColorSpace;
use gpu_vulkan::sync::import_wait_fence;
use isp_model::color::chromaticity::Chromaticity;
use isp_model::exposure::ExposureGain;
use isp_model::output::OutputProfile;
use isp_vulkan::viewfinder::gamut_for_display;
use raw_frame_stream::RawFrameLease;

use super::secondary_isp::SecondaryIspChain;
use super::{DualCamCoordinator, LOG_TARGET, PendingSecondaryFrame, PreparedSecondary};
use crate::vulkan_backend::camera::isp_params::ParamsOutcome;

impl DualCamCoordinator {
    /// Готовит пришедший кадр второй камеры (`NewFrame`) либо возвращает его камере с учтённым отказом.
    pub(super) fn prepare_new_lease(
        &mut self,
        lease: RawFrameLease,
        serial: SubmissionSerial,
        display_color_space: DisplayColorSpace,
        output_profile: OutputProfile,
        fallback_white: Chromaticity,
        gpu_idle: bool,
    ) -> PreparedSecondary {
        self.bind_stream_if_changed(lease.passport());
        // Граница RAW-сцены: первый кадр сцены начинает удержание белого заново ДО того, как по нему считается белая.
        self.note_frame_for_scene_reset(lease.passport());
        let gamut = gamut_for_display(display_color_space);
        let white = self.resolve_white(lease.passport(), fallback_white);
        let decision = self.params.prepare_with_output_profile(
            lease.passport(),
            white,
            ExposureGain::UNITY,
            gamut,
            output_profile,
        );
        let (ParamsOutcome::Resolved | ParamsOutcome::Unchanged | ParamsOutcome::ReusedAfterFailure(_)) =
            decision.outcome
        else {
            self.diagnostics.secondary_frame_failures += 1;
            lease.release_unused();
            return PreparedSecondary::ReuseCached;
        };
        let Some(params) = self.params.current().cloned() else {
            self.diagnostics.secondary_frame_failures += 1;
            lease.release_unused();
            return PreparedSecondary::ReuseCached;
        };

        let need_new_chain = self
            .isp_chain
            .as_ref()
            .is_none_or(|chain| !chain.matches_passport(lease.passport(), self.frame_slots));
        if need_new_chain {
            if self.isp_chain.is_some() && (!gpu_idle || self.last_isp_chain_serial.is_some()) {
                // Дожидаемся завершения всех submit, читавших старую GPU-цепочку, перед её заменой: кадр
                // возвращается камере и учитывается (не исчезает молча).
                self.diagnostics.secondary_frames_dropped_awaiting_chain += 1;
                lease.release_unused();
                return PreparedSecondary::ReuseCached;
            }
            match SecondaryIspChain::new(&self.context, &self.isp_config, self.frame_slots, lease.passport()) {
                Ok(chain) => self.isp_chain = Some(chain),
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "не удалось создать SecondaryIspChain");
                    self.diagnostics.secondary_frame_failures += 1;
                    lease.release_unused();
                    return PreparedSecondary::ReuseCached;
                }
            }
        }

        let source = match self.importer.import_frame(&lease, serial) {
            Ok(source) => source,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка импорта кадра второй камеры");
                self.diagnostics.secondary_frame_failures += 1;
                lease.release_unused();
                return PreparedSecondary::ReuseCached;
            }
        };
        let wait = match lease
            .acquire_fence()
            .map_err(|error| error.to_string())
            .and_then(|fence| import_wait_fence(&self.context, fence).map_err(|e| e.to_string()))
        {
            Ok(wait) => wait,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка acquire-fence второй камеры");
                self.diagnostics.secondary_frame_failures += 1;
                lease.release_unused();
                return PreparedSecondary::ReuseCached;
            }
        };

        self.diagnostics.secondary_frames_imported += 1;
        let passport = lease.passport();
        PreparedSecondary::NewFrame(Box::new(PendingSecondaryFrame {
            orientation: passport.stream.sensor_orientation,
            sequence: passport.sequence.0,
            lease,
            wait,
            source,
            params,
            stream: self.stream_generation,
            display_color_space,
        }))
    }
}
